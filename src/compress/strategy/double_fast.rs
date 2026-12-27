//! Double-fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_doubleFast_noDict_generic` (`zstd_double_fast.c`,
//! `ZSTD_dfast = 2`).
//!
//! Unlike the fast path, the double-fast path searches two positions per
//! iteration (ip and ip1), uses `kStepIncr = 1 << kSearchStrength` (256) and
//! two hash tables (long: hashLog / 8 bytes; small: chainLog / minMatch). No
//! chain table. It returns sequences carrying the raw C `offBase` values
//! (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::common::{REP_START, REP_START_LEN, RepStartType, count_match};
use crate::compress::block::{
    EncodeBodyCtx, PrevHufTable, RLE_MAX_LENGTH, encode_compressed_body, min_gain,
};
use crate::compress::hash_table::{hash_long_from_le, hash_ptr, hash_small_from_le};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::{CompressSeq, FseEntropy, resolve_off_codes};
use crate::error::Error;
use crate::workspace::{EntropyScratch, SequenceScratch};

const HASH_READ_SIZE: usize = 8;
const K_STEP_INCR: usize = 1 << 8; // 1 << kSearchStrength (kSearchStrength = 8)

fn hash_long(data: &[u8], hlog: u8) -> usize {
    usize::try_from(hash_ptr(data, hlog, MinMatch::MinMatch8)).unwrap_or(0)
}

fn hash_small(data: &[u8], hlog: u8, mls: MinMatch) -> usize {
    usize::try_from(hash_ptr(data, hlog, mls)).unwrap_or(0)
}

/// Tagged dict-table lookup (C `ZSTD_SHORT_CACHE_TAG_BITS`): bucket is the
/// top `hlog` bits of the `hlog + 8` hash, tag is its low 8 bits. Returns 0
/// when the stored tag does not match, mirroring `dictTagsMatch*` checks.
fn dict_long_lookup(table: &[u32], u64_le: u64, dict_hlog: u8) -> usize {
    let full = hash_long_from_le(u64_le, dict_hlog + 8);
    let bucket = full >> 8;
    let entry = table
        .get(bucket & table.len().saturating_sub(1))
        .copied()
        .unwrap_or(0);
    if (entry as usize & 255) != (full & 255) {
        return 0;
    }
    (entry >> 8) as usize
}

fn dict_small_lookup(
    table: &[u32],
    u64_le: u64,
    u32_le: u32,
    mls: MinMatch,
    dict_hlog: u8,
) -> usize {
    let full = hash_small_from_le(u64_le, u32_le, mls, dict_hlog + 8);
    let bucket = full >> 8;
    let entry = table
        .get(bucket & table.len().saturating_sub(1))
        .copied()
        .unwrap_or(0);
    if (entry as usize & 255) != (full & 255) {
        return 0;
    }
    (entry >> 8) as usize
}

/// Native-endian fixed-width reads: identical to `common::read_ne32` /
/// `read_ne64` (0 on out-of-bounds), inlined. Hot-path positions are always
/// within `data`, but keep the bounds check instead of direct indexing so a
/// raw table with an out-of-range index can't panic.
fn ne32(data: &[u8], index: usize) -> u32 {
    data.get(index..)
        .and_then(|s| s.first_chunk::<4>())
        .map_or(0, |bytes| u32::from_ne_bytes(*bytes))
}

fn ne64(data: &[u8], index: usize) -> u64 {
    data.get(index..)
        .and_then(|s| s.first_chunk::<8>())
        .map_or(0, |bytes| u64::from_ne_bytes(*bytes))
}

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
    /// Per-block (not per-segment) first-block flag: C `isFirstBlock` is
    /// cleared after a whole block, not after an LDM segment.
    pub(crate) first_block: bool,
    /// Prefix is a real dictionary (first job), not a contiguous MT overlap
    /// prefix: C keeps the dictionary valid while `iend - window <= prefix_len`,
    /// using the extDict bounds instead of the noDict `iend - window` bound.
    pub(crate) dict_prefix: bool,
    /// `AttachDict` path: dict tables are built separately (`CDict` params).
    pub(crate) attach: bool,
    pub(crate) dict_params: Option<CParams>,
    pub(crate) dict_long_table: &'a mut Vec<u32>,
    pub(crate) dict_small_table: &'a mut Vec<u32>,
}

/// Shared match-search context for the `check_*_match` arms: the mutable
/// output vectors plus the search position/bookkeeping.
struct MatchSearchCtx<'a> {
    sequences: &'a mut Vec<CompressSeq>,
    literals: &'a mut Vec<u8>,
    ip: &'a mut usize,
    ip1: usize,
    hl1: usize,
    prefix_start: usize,
    step: usize,
    curr: usize,
    /// Native-endian read of the current position — reused for both checks
    /// instead of re-reading 4/8 bytes twice per iteration.
    cur64: u64,
    cur32: u32,
    /// Native-endian read of ip1 — reused for the `idx_l1` comparison instead of
    /// re-reading 8 bytes per iteration.
    ip1_native: u64,
}

struct DoubleFastState<'a> {
    data: &'a [u8],
    hash_long: &'a mut Vec<u32>,
    hash_small: &'a mut Vec<u32>,
    anchor: usize,
    offset: [u32; 2],
    offset_saved: [u32; 2],
    hlog_long: u8,
    hlog_small: u8,
    mls: MinMatch,
    iend: usize,
    ilimit: usize,
    prefix_len: usize,
    dict_valid: bool,
    attach: bool,
    dict_hlog_long: u8,
    dict_hlog_small: u8,
    dict_long: &'a mut Vec<u32>,
    dict_small: &'a mut Vec<u32>,
}

impl DoubleFastState<'_> {
    /// Pushes a sequence (literals copied from `anchor..end`) into `sequences`.
    fn store_seq(
        &self,
        sequences: &mut Vec<CompressSeq>,
        literals: &mut Vec<u8>,
        end: usize,
        off_base: u32,
        match_length: usize,
    ) -> Result<(), Error> {
        let lit_len = end - self.anchor;
        literals.extend_from_slice(&self.data[self.anchor..end]);
        sequences.push(CompressSeq {
            literals_length: u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?,
            off_base,
            match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
        });
        Ok(())
    }

    /// Complementary insertion + immediate repcode drain after a match.
    /// `curr` is the search position of the match (pre-backward-extension ip);
    /// the match ends at `ip` (already advanced past `m_length`).
    fn finish_match(
        &mut self,
        sequences: &mut Vec<CompressSeq>,
        curr: usize,
        mut ip: usize,
    ) -> Result<(), Error> {
        if ip > self.ilimit {
            return Ok(());
        }
        // Complementary insertion
        let index_to_insert = curr + 2;
        self.hash_long[hash_long(&self.data[index_to_insert..], self.hlog_long)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 1 {
            self.hash_long[hash_long(&self.data[ip - 2..], self.hlog_long)] =
                u32::try_from(ip - 2).map_err(|_| Error::InvalidBlock)?;
        }
        self.hash_small[hash_small(&self.data[index_to_insert..], self.hlog_small, self.mls)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 0 {
            self.hash_small[hash_small(&self.data[ip - 1..], self.hlog_small, self.mls)] =
                u32::try_from(ip - 1).map_err(|_| Error::InvalidBlock)?;
        }
        // Immediate repcode drain
        while ip <= self.ilimit && self.offset[1] > 0 {
            let Some(target) = ip.checked_sub(self.offset[1] as usize) else {
                break;
            };
            if !self.repcode_target_ok(target) || ne32(self.data, ip) != ne32(self.data, target) {
                break;
            }
            let r_length = count_match(self.data, ip + 4, target + 4, self.iend) + 4;
            self.offset.swap(1, 0);
            self.hash_small[hash_small(&self.data[ip..], self.hlog_small, self.mls)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            self.hash_long[hash_long(&self.data[ip..], self.hlog_long)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            sequences.push(CompressSeq {
                literals_length: 0,
                off_base: 1, // REPCODE1_TO_OFFBASE
                match_length: u32::try_from(r_length).map_err(|_| Error::InvalidBlock)?,
            });
            ip += r_length;
            self.anchor = ip;
        }
        Ok(())
    }

    /// Backward-extension bound for a match at `match_pos`: 0 for a
    /// dictionary match, `prefix_len` for an input match when the dict is
    /// valid (C extDict), otherwise the window-low `prefix_start`.
    const fn backward_bound(&self, match_pos: usize, prefix_start: usize) -> usize {
        if self.dict_valid {
            if match_pos < self.prefix_len {
                0
            } else {
                self.prefix_len
            }
        } else {
            prefix_start
        }
    }

    /// Back-extension of a match: compares 8 bytes at a time while at least 8
    /// bytes are common, then finishes with a byte-wise tail. `anchor` and
    /// `bound` are the limits.
    fn extend_backward(
        data: &[u8],
        mut ip_e: usize,
        mut match_pos: usize,
        mut m_length: usize,
        anchor: usize,
        bound: usize,
    ) -> (usize, usize) {
        loop {
            let d = ip_e
                .saturating_sub(anchor)
                .min(match_pos.saturating_sub(bound));
            if d < 8 {
                break;
            }
            // d >= 8, so both slices always exist — still use .get() to stay
            // panic-free (no .unwrap()).
            let (Some(&a_bytes), Some(&b_bytes)) = (
                data.get(ip_e - 8..ip_e).and_then(|s| s.first_chunk::<8>()),
                data.get(match_pos - 8..match_pos)
                    .and_then(|s| s.first_chunk::<8>()),
            ) else {
                break;
            };
            let diff = u64::from_ne_bytes(a_bytes) ^ u64::from_ne_bytes(b_bytes);
            if diff == 0 {
                ip_e -= 8;
                match_pos -= 8;
                m_length += 8;
                continue;
            }
            // Matching suffix from the end: little-endian byte order puts the
            // end bytes in the MSB side, big-endian in the LSB side.
            let k = cfg_select! {
                target_endian = "little" => diff.leading_zeros(),
                target_endian = "big" => diff.trailing_zeros(),
            } as usize
                / 8;
            ip_e -= k;
            match_pos -= k;
            m_length += k;
            // The byte at the matched boundary is guaranteed to mismatch —
            // no further backward scan is needed.
            break;
        }
        while ip_e > anchor && match_pos > bound && data[ip_e - 1] == data[match_pos - 1] {
            ip_e -= 1;
            match_pos -= 1;
            m_length += 1;
        }
        (ip_e, m_length)
    }

    /// A repcode target in the last 4 bytes of the dictionary segment is
    /// rejected: C `ZSTD_index_overlap_check` requires the 4-byte read at
    /// the target to stay inside the (non-contiguous) dictionary buffer.
    /// The merged Rust window is contiguous, so the read would silently
    /// cross into the input and must be rejected to match C.
    const fn repcode_target_ok(&self, target: usize) -> bool {
        !(target < self.prefix_len && target + 4 > self.prefix_len)
    }

    /// Repcode check (`offset_1`): emit a `REPCODE1` match.
    fn check_repcode(
        &mut self,
        sequences: &mut Vec<CompressSeq>,
        literals: &mut Vec<u8>,
        data: &[u8],
        ip: &mut usize,
        curr: usize,
    ) -> Result<bool, Error> {
        let Some(target) = (*ip + 1).checked_sub(self.offset[0] as usize) else {
            return Ok(false);
        };
        if self.offset[0] > 0
            && self.repcode_target_ok(target)
            && ne32(data, target) == ne32(data, *ip + 1)
        {
            let m_length = count_match(data, *ip + 1 + 4, target + 4, self.iend) + 4;
            *ip += 1;
            self.store_seq(sequences, literals, *ip, 1, m_length)?; // REPCODE1_TO_OFFBASE = 1
            self.anchor = *ip + m_length;
            *ip = self.anchor;
            self.finish_match(sequences, curr, *ip)?;
            *ip = self.anchor;
            return Ok(true);
        }
        Ok(false)
    }

    /// First matchFound: long-hash match (using a dummy address if idx < `prefix_start`).
    fn check_long_match(
        &mut self,
        ctx: &mut MatchSearchCtx<'_>,
        long_idx0: usize,
        dict_idx0: usize,
    ) -> Result<bool, Error> {
        let data = self.data;
        let main_ok = if self.attach {
            long_idx0 >= self.prefix_len
        } else {
            self.dict_valid || long_idx0 > ctx.prefix_start
        };
        if main_ok && ne64(data, long_idx0) == ctx.cur64 {
            let mut m_length = count_match(data, *ctx.ip + 8, long_idx0 + 8, self.iend) + 8;
            let offset = u32::try_from(*ctx.ip - long_idx0).map_err(|_| Error::InvalidBlock)?;
            let match_pos = long_idx0;
            let mut ip_e = *ctx.ip;
            let (new_ip_e, new_m_length) = Self::extend_backward(
                data,
                ip_e,
                match_pos,
                m_length,
                self.anchor,
                self.backward_bound(match_pos, ctx.prefix_start),
            );
            ip_e = new_ip_e;
            m_length = new_m_length;
            *ctx.ip = ip_e;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?; // OFFSET_TO_OFFBASE
            self.offset[1] = self.offset[0];
            self.offset[0] = offset;
            if ctx.step < 4 {
                self.hash_long[ctx.hl1] =
                    u32::try_from(ctx.ip1).map_err(|_| Error::InvalidBlock)?;
            }
            self.anchor = *ctx.ip + m_length;
            *ctx.ip = self.anchor;
            self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
            *ctx.ip = self.anchor;
            return Ok(true);
        }
        if self.attach && dict_idx0 > 0 && ne64(data, dict_idx0) == ctx.cur64 {
            let mut m_length = count_match(data, *ctx.ip + 8, dict_idx0 + 8, self.iend) + 8;
            let offset = u32::try_from(*ctx.ip - dict_idx0).map_err(|_| Error::InvalidBlock)?;
            let (new_ip_e, new_m_length) = Self::extend_backward(
                data,
                *ctx.ip,
                dict_idx0,
                m_length,
                self.anchor,
                self.backward_bound(dict_idx0, ctx.prefix_start),
            );
            *ctx.ip = new_ip_e;
            m_length = new_m_length;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?;
            self.offset[1] = self.offset[0];
            self.offset[0] = offset;
            if ctx.step < 4 {
                self.hash_long[ctx.hl1] =
                    u32::try_from(ctx.ip1).map_err(|_| Error::InvalidBlock)?;
            }
            self.anchor = *ctx.ip + m_length;
            *ctx.ip = self.anchor;
            self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
            *ctx.ip = self.anchor;
            return Ok(true);
        }
        Ok(false)
    }

    /// Short match, then `_search_next_long`: after a short candidate
    /// (main first, dict only in attach mode) check both long+1 candidates
    /// (main first, then dict). A long+1 match is taken unconditionally in
    /// attach mode (C `dictMatchState`); otherwise it must beat the short match.
    fn check_short_match(
        &mut self,
        ctx: &mut MatchSearchCtx<'_>,
        small_idx0: usize,
        idx_l1: usize,
        dict_small_idx0: usize,
        dict_idx_l1: usize,
    ) -> Result<bool, Error> {
        let data = self.data;
        let ip1 = ctx.ip1;

        let main_small_ok = if self.attach {
            small_idx0 > self.prefix_len
        } else {
            self.dict_valid || small_idx0 > ctx.prefix_start
        };
        let short_idx = if main_small_ok && ne32(data, small_idx0) == ctx.cur32 {
            small_idx0
        } else if self.attach && dict_small_idx0 > 0 && ne32(data, dict_small_idx0) == ctx.cur32 {
            dict_small_idx0
        } else {
            return Ok(false);
        };

        let mut m_length = count_match(data, *ctx.ip + 4, short_idx + 4, self.iend) + 4;
        let mut offset = u32::try_from(*ctx.ip - short_idx).map_err(|_| Error::InvalidBlock)?;
        let mut match_pos = short_idx;
        let mut ip_e = *ctx.ip;

        let main_l1_ok = if self.attach {
            idx_l1 >= self.prefix_len
        } else {
            self.dict_valid || idx_l1 > ctx.prefix_start
        };
        let mut long_selected = false;
        if main_l1_ok && ne64(data, idx_l1) == ctx.ip1_native {
            let l1_len = count_match(data, ip1 + 8, idx_l1 + 8, self.iend) + 8;
            if self.attach || l1_len > m_length {
                ip_e = ip1;
                m_length = l1_len;
                offset = u32::try_from(ip_e - idx_l1).map_err(|_| Error::InvalidBlock)?;
                match_pos = idx_l1;
                long_selected = true;
            }
        }
        if !long_selected && dict_idx_l1 > 0 && ne64(data, dict_idx_l1) == ctx.ip1_native {
            let l1_len = count_match(data, ip1 + 8, dict_idx_l1 + 8, self.iend) + 8;
            if self.attach || l1_len > m_length {
                ip_e = ip1;
                m_length = l1_len;
                offset = u32::try_from(ip_e - dict_idx_l1).map_err(|_| Error::InvalidBlock)?;
                match_pos = dict_idx_l1;
            }
        }

        let (new_ip_e, new_m_length) = Self::extend_backward(
            data,
            ip_e,
            match_pos,
            m_length,
            self.anchor,
            self.backward_bound(match_pos, ctx.prefix_start),
        );
        ip_e = new_ip_e;
        m_length = new_m_length;

        *ctx.ip = ip_e;
        self.store_seq(
            ctx.sequences,
            ctx.literals,
            *ctx.ip,
            offset.saturating_add(3),
            m_length,
        )?;
        self.offset[1] = self.offset[0];
        self.offset[0] = offset;
        if ctx.step < 4 {
            self.hash_long[ctx.hl1] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
        }
        self.anchor = *ctx.ip + m_length;
        *ctx.ip = self.anchor;
        self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
        *ctx.ip = self.anchor;
        Ok(true)
    }
}

/// C `_cleanup` rotation on offsets (saved offsets move forward).
const fn cleanup_offsets(state: &mut DoubleFastState<'_>) {
    state.offset_saved[1] = if state.offset_saved[0] != 0 && state.offset[0] != 0 {
        state.offset_saved[0]
    } else {
        state.offset_saved[1]
    };
}

/// Mutable access to the retained history fields of a `DoubleFastShared` —
/// disjoint from the hash tables held by the matcher state.
struct SharedUpdates<'a> {
    offset: &'a mut RepStartType,
    offset_saved: &'a mut [u32; 2],
}

/// Block-encoding context for finishing a block: the byte range/params plus
/// the mutable literal/sequence outputs.
struct BlockEncodingCtx<'a> {
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    params: CParams,
    iend: usize,
    max_block_size: usize,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut [CompressSeq],
    probe_body: &'a mut Vec<u8>,
    prev_huf: Option<&'a PrevHufTable>,
    prev_fse: &'a FseEntropy,
    first_block: bool,
}

/// Finalizes the block: appends trailing literals, runs the decode-simulation
/// repair pass, mutates the retained history, and rotates saved offsets.
fn finish_block(
    state: &mut DoubleFastState<'_>,
    history: &mut SharedUpdates<'_>,
    ctx: &mut BlockEncodingCtx<'_>,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) {
    ctx.probe_body.clear();
    if state.anchor < ctx.iend {
        ctx.literals
            .extend_from_slice(&ctx.data[state.anchor..ctx.iend]);
    }
    // Decode simulation + repcode repair pass (C `ZSTD_seqStore_resolveOffCodes`):
    // replaces invalid repcodes in the seqStore with the compression-resolved
    // plain offsets, and yields the decode-simulated rep history (dRep) the
    // decoder would reconstruct from the emitted seqs.
    let initial_rep = *history.offset;
    let d_rep = resolve_off_codes(ctx.sequences, initial_rep);
    // Only a compressed block mutates the retained history (C:
    // `ZSTD_compressSeqStore_singleBlock` resets dRep to dRepOriginal on raw/RLE
    // emission). The matcher doesn't know whether the caller will compress this
    // block, so it replays `finish_compressed`'s decision: `Ok` alone is not
    // enough, since `encode_compressed_body` also returns `Ok` for the
    // raw-fallback section. The probe must use the same previous entropy
    // tables and per-block `first_block` as `finish_compressed` — a repeat
    // table changes `section.size`/`probe_body.len()` (mintc, Huffman/FSE
    // reuse), so `None`/`default` can flip the compressed/raw/RLE decision.
    let block_data = &ctx.data[ctx.block_start..ctx.block_end];
    let first_block = ctx.first_block;
    let body_ctx = EncodeBodyCtx {
        params: ctx.params,
        prev_huf: ctx.prev_huf,
        prev_fse: ctx.prev_fse,
        max_block_size: ctx.max_block_size,
        entropy,
        sequences: seq_scratch,
    };
    let compressed = match encode_compressed_body(
        block_data,
        ctx.literals,
        ctx.sequences,
        ctx.probe_body,
        body_ctx,
    ) {
        Ok(section) => {
            let is_rle = !first_block
                && section.size < RLE_MAX_LENGTH
                && !block_data.is_empty()
                && block_data.iter().all(|&b| b == block_data[0]);
            !is_rle
                && section.size
                    < block_data
                        .len()
                        .saturating_sub(min_gain(block_data.len(), ctx.params.strategy))
                && ctx.probe_body.len() < block_data.len()
        }
        Err(_) => false,
    };
    if compressed {
        history.offset[0] = d_rep[0];
        history.offset[1] = d_rep[1];
        // rep[2] is never carried forward: C's single-block path never calls
        // `resolveOffCodes` and `_cleanup` never writes rep[2] (rep[0..1] only),
        // so the inherited rep[2] (repStartValue[2] = 8) is carried unchanged.
        // (L2)
    }
    // _cleanup (C zstd_double_fast.c:241-251): rotate saved offsets. The
    // rotation moves offsetSaved1 into offsetSaved2 when offset_1 became
    // valid during this block. The next block is still handed the decode-sim
    // history above (deliberately replacing the matcher's raw cleanup rep,
    // see the 3.4.5 decode-history design); offsetSaved1/2 are block-local and
    // never leaked into the next block, matching C's fresh per-block init.
    cleanup_offsets(state);
    *history.offset_saved = state.offset_saved;
}

/// Clamps rep offsets beyond the window (C init); saves the overflow into saved1/2.
pub(crate) fn clamp_rep_offsets(
    offset: &mut [u32; 2],
    offset_saved: &mut [u32; 2],
    ip: usize,
    window_size: usize,
) -> Result<(), Error> {
    let window_low = ip.saturating_sub(window_size);
    let max_rep = ip - window_low;
    if offset[1] > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        offset_saved[1] = offset[1];
        offset[1] = 0;
    }
    if offset[0] > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        offset_saved[0] = offset[0];
        offset[0] = 0;
    }
    Ok(())
}

/// The outer double-fast match loop (C `ZSTD_compressBlock_doubleFast_noDict_generic`).
fn run_outer(
    state: &mut DoubleFastState<'_>,
    ip: &mut usize,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
    data: &[u8],
    hlog_long: u8,
    prefix_start: usize,
) -> Result<(), Error> {
    // Hoist the u32 range check: any stored position is <= iend, so
    // `curr as u32` below never truncates.
    let _max_u32 = u32::try_from(state.iend).map_err(|_| Error::InvalidBlock)?;

    'outer: loop {
        let mut step = 1usize;
        let mut next_step = *ip + K_STEP_INCR;
        let mut ip1 = *ip + step;
        if ip1 > state.ilimit {
            break 'outer;
        }

        let long_mask = state.hash_long.len().saturating_sub(1);
        let small_mask = state.hash_small.len().saturating_sub(1);

        loop {
            // One 8-byte load for the current position — reused for the long hash,
            // the small hash (LE views) and the native-endian comparisons.
            let Some(&cur_bytes) = data.get(*ip..).and_then(|s| s.first_chunk::<8>()) else {
                break 'outer;
            };
            let cur64 = u64::from_ne_bytes(cur_bytes);
            let cur32 = u32::from_ne_bytes(*cur_bytes.first_chunk::<4>().unwrap_or(&[0; 4]));
            let cur_le = u64::from_le_bytes(cur_bytes);
            let u32_le = u32::from_le_bytes(*cur_bytes.first_chunk::<4>().unwrap_or(&[0; 4]));

            let hl0 = hash_long_from_le(cur_le, hlog_long);
            let long_idx0 = state.hash_long[hl0 & long_mask] as usize;
            let dict_long_idx0 = dict_long_lookup(state.dict_long, cur_le, state.dict_hlog_long);
            let hs0 = hash_small_from_le(cur_le, u32_le, state.mls, state.hlog_small);
            let small_idx0 = state.hash_small[hs0 & small_mask] as usize;
            let dict_small_idx0 = dict_small_lookup(
                state.dict_small,
                cur_le,
                u32_le,
                state.mls,
                state.dict_hlog_small,
            );
            let curr = *ip;

            // curr <= ilimit <= iend < u32::MAX (checked above).
            #[expect(
                clippy::cast_possible_truncation,
                reason = "curr <= ilimit <= iend <= data.len() < u32::MAX"
            )]
            let curr_u32 = curr as u32;
            state.hash_long[hl0 & long_mask] = curr_u32;
            state.hash_small[hs0 & small_mask] = curr_u32;

            if state.check_repcode(sequences, literals, data, ip, curr)? {
                continue 'outer;
            }

            let Some(&ip1_bytes) = data.get(ip1..).and_then(|s| s.first_chunk::<8>()) else {
                break;
            };
            let hl1 = hash_long_from_le(u64::from_le_bytes(ip1_bytes), hlog_long);
            let ip1_native = u64::from_ne_bytes(ip1_bytes);

            let mut match_ctx = MatchSearchCtx {
                sequences,
                literals,
                ip,
                ip1,
                hl1,
                prefix_start,
                step,
                curr,
                cur64,
                cur32,
                ip1_native,
            };

            if state.check_long_match(&mut match_ctx, long_idx0, dict_long_idx0)? {
                continue 'outer;
            }

            let idx_l1 = state.hash_long[hl1 & long_mask] as usize;
            let dict_idx_l1 = dict_long_lookup(
                state.dict_long,
                u64::from_le_bytes(ip1_bytes),
                state.dict_hlog_long,
            );

            if state.check_short_match(
                &mut match_ctx,
                small_idx0,
                idx_l1,
                dict_small_idx0,
                dict_idx_l1,
            )? {
                continue 'outer;
            }

            if ip1 >= next_step {
                step += 1;
                next_step += K_STEP_INCR;
            }
            *ip = ip1;
            ip1 += step;

            if ip1 > state.ilimit {
                break;
            }
        }
        break 'outer;
    }
    Ok(())
}

/// Job-level table initialization (once per job) plus per-block state
/// construction. Returns `(state, ip, prefix_start, hlog_long, iend)`.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the per-segment DoubleFastSegmentInput fields"
)]
fn init_double_fast_state<'a, 'b>(
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    prefix_len: usize,
    dict_prefix: bool,
    params: &'b CParams,
    long_table: &'a mut Vec<u32>,
    small_table: &'a mut Vec<u32>,
    dict_long_table: &'a mut Vec<u32>,
    dict_small_table: &'a mut Vec<u32>,
    dict_params: Option<&'b CParams>,
    attach: bool,
    shared: &'b mut DoubleFastShared,
) -> Result<(DoubleFastState<'a>, usize, usize, u8, usize), Error> {
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    let mls = params.min_match;
    let window_size = 1usize << params.window_log.get();

    // Job-level initialization (once per job). Non-first MT jobs (prefix loaded)
    // mirror the C reference worker path: rep=[0,0,0] (`ZSTD_invalidateRepCodes`),
    // forceMaxWindow=true (loadedDictEnd=0, no ext-dict semantics),
    // deterministicRefPrefix=0 (prefix treated as raw content). Only the
    // no-prefix case keeps the repStartValue seeding from `new`.
    if long_table.is_empty() {
        long_table.resize(1usize << hlog_long, 0);
    }
    if small_table.is_empty() {
        small_table.resize(1usize << hlog_small, 0);
    }
    let (dict_hlog_long, dict_hlog_small) = match dict_params {
        Some(d) => (d.hash_log.get(), d.chain_log.get()),
        None => (hlog_long, hlog_small),
    };
    if attach {
        if dict_long_table.is_empty() {
            dict_long_table.resize(1usize << dict_hlog_long, 0);
        }
        if dict_small_table.is_empty() {
            dict_small_table.resize(1usize << dict_hlog_small, 0);
        }
        if !shared.initialized {
            shared.offset = REP_START;
            // Build the dict tables (C `ZSTD_fillDoubleHashTableForCDict`,
            // dtlm_full: every position, tagged indices via `ZSTD_writeTaggedIndex`).
            let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
            let mut ip = 0usize;
            while ip + 2 <= fi_end {
                for i in 0..3 {
                    let lg_full =
                        hash_ptr(&data[ip + i..], dict_hlog_long + 8, MinMatch::MinMatch8);
                    let lg_bucket = (lg_full >> 8) as usize;
                    if i == 0 {
                        let sm_full = hash_ptr(&data[ip + i..], dict_hlog_small + 8, mls);
                        dict_small_table[(sm_full >> 8) as usize] = u32::try_from(ip + i)
                            .map_err(|_| Error::InvalidBlock)?
                            .checked_shl(8)
                            .map_or(0, |v| v | (sm_full & 255));
                    }
                    if i == 0 || dict_long_table[lg_bucket] == 0 {
                        dict_long_table[lg_bucket] = u32::try_from(ip + i)
                            .map_err(|_| Error::InvalidBlock)?
                            .checked_shl(8)
                            .map_or(0, |v| v | (lg_full & 255));
                    }
                }
                ip += 3;
            }
            shared.initialized = true;
        }
    } else if !shared.initialized {
        if prefix_len > 0 {
            shared.offset = [0; REP_START_LEN as usize];
            // Seed the hash tables with prefix positions (C fill loop,
            // `ip + 2 <= iend`, dtlm=fast → extras skipped; iend =
            // prefix_len - HASH_READ_SIZE as `end - HASH_READ_SIZE`).
            let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
            let mut ip = 0usize;
            while ip + 2 <= fi_end {
                let lg = hash_long(&data[ip..], hlog_long);
                let ls = hash_small(&data[ip..], hlog_small, mls);
                long_table[lg] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
                small_table[ls] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
                ip += 3;
            }
        }
        shared.initialized = true;
    }

    let iend = block_end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);
    let prefix_start = iend.saturating_sub(window_size);
    // Dictionary still within the window (C `loadedDictEnd` not yet
    // invalidated): extDict bounds apply, not the noDict window bound.
    let dict_valid = prefix_len > 0 && dict_prefix && prefix_start <= prefix_len;

    let mut state = DoubleFastState {
        data,
        hash_long: long_table,
        hash_small: small_table,
        anchor: block_start,
        offset: [shared.offset[0], shared.offset[1]],
        offset_saved: [0, 0],
        hlog_long,
        hlog_small,
        mls,
        iend,
        ilimit,
        prefix_len,
        dict_valid,
        attach,
        dict_hlog_long,
        dict_hlog_small,
        dict_long: dict_long_table,
        dict_small: dict_small_table,
    };
    let ip = if dict_valid {
        block_start
    } else {
        block_start + usize::from(block_start == prefix_start)
    };
    // Dict-valid rep clamp uses low bound 0 (max_rep = ip), not window.
    let clamp_window = if dict_valid { ip } else { window_size };
    clamp_rep_offsets(&mut state.offset, &mut state.offset_saved, ip, clamp_window)?;

    Ok((state, ip, prefix_start, hlog_long, iend))
}

/// Runs the double-fast matchfinder on one block and returns `(literals, sequences)`.
pub(crate) fn double_fast_sequences(
    input: DoubleFastSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let DoubleFastSegmentInput {
        data,
        block_start,
        block_end,
        prefix_len,
        params,
        long_table,
        small_table,
        shared,
        max_block_size,
        entropy,
        seq_scratch,
        probe_body,
        prev_huf,
        prev_fse,
        first_block,
        dict_prefix,
        attach,
        dict_params,
        dict_long_table,
        dict_small_table,
    } = input;
    if block_end <= block_start {
        return Ok(());
    }

    let (mut state, mut ip, prefix_start, hlog_long, iend) = init_double_fast_state(
        data,
        block_start,
        block_end,
        prefix_len,
        dict_prefix,
        params,
        long_table,
        small_table,
        dict_long_table,
        dict_small_table,
        dict_params.as_ref(),
        attach,
        shared,
    )?;

    literals.clear();
    sequences.clear();

    run_outer(
        &mut state,
        &mut ip,
        literals,
        sequences,
        data,
        hlog_long,
        prefix_start,
    )?;

    let mut history = SharedUpdates {
        offset: &mut shared.offset,
        offset_saved: &mut shared.offset_saved,
    };
    finish_block(
        &mut state,
        &mut history,
        &mut BlockEncodingCtx {
            data,
            block_start,
            block_end,
            params: *params,
            iend,
            max_block_size,
            literals,
            sequences,
            probe_body,
            prev_huf,
            prev_fse,
            first_block,
        },
        entropy,
        seq_scratch,
    );

    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test helper mirrors DoubleFastSegmentInput"
)]
fn run_block_explicit(
    data: &[u8],
    base: usize,
    block_end: usize,
    params: &CParams,
    max_block_size: usize,
    shared: &mut DoubleFastShared,
    prev_huf: Option<&PrevHufTable>,
    prev_fse: &FseEntropy,
    first_block: bool,
) -> (Vec<u8>, Vec<CompressSeq>) {
    let mut entropy = EntropyScratch::default();
    let mut sequences_scratch = SequenceScratch::default();
    let mut long_table = Vec::new();
    let mut small_table = Vec::new();
    let mut dict_long_table = Vec::new();
    let mut dict_small_table = Vec::new();
    let mut probe_body = Vec::new();
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    double_fast_sequences(
        DoubleFastSegmentInput {
            data,
            block_start: base,
            block_end,
            prefix_len: 0usize,
            params,
            long_table: &mut long_table,
            small_table: &mut small_table,
            shared,
            max_block_size,
            entropy: &mut entropy,
            seq_scratch: &mut sequences_scratch,
            probe_body: &mut probe_body,
            prev_huf,
            prev_fse,
            first_block,
            dict_prefix: false,
            attach: false,
            dict_params: None,
            dict_long_table: &mut dict_long_table,
            dict_small_table: &mut dict_small_table,
        },
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    (literals, sequences)
}

#[cfg(test)]
fn run_block(
    data: &[u8],
    base: usize,
    block_end: usize,
    params: &CParams,
    max_block_size: usize,
    shared: &mut DoubleFastShared,
) -> (Vec<u8>, Vec<CompressSeq>) {
    run_block_explicit(
        data,
        base,
        block_end,
        params,
        max_block_size,
        shared,
        None,
        &FseEntropy::default(),
        base == 0,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        dict_long_lookup, dict_small_lookup, hash_ptr, init_double_fast_state, run_block,
        run_block_explicit,
    };
    use crate::common::{REP_START, RepStartType};
    use crate::compress::block::{
        EncodeBodyCtx, PrevHufTable, encode_compressed_body, max_block_size,
    };
    use crate::compress::params::{MinMatch, ParamOverrides, params_for_level_and_size};
    use crate::compress::sequences::{
        CompressSeq, FseEntropy, RepeatMode, demote_offcode_repeat_mode,
    };
    use crate::compress::split_plan::optimal_block_size;
    use crate::parameters::Strategy;
    use crate::test_util::text_data;
    use std::num::NonZeroU8;

    /// Repeats a short plain-text signature so the matcher finds a plain
    /// match during the block.
    fn repeat_data(n: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(n);
        let pattern = b"the quick brown fox jumps over the lazy dog\n";
        while buf.len() < n {
            buf.extend_from_slice(pattern);
        }
        buf.truncate(n);
        buf
    }

    /// Derive the entropy tables `finish_compressed` would carry forward
    /// after encoding a block: a fresh Huffman table as `Check`, and the
    /// next FSE state demoted (`Valid -> Check` for offcode).
    fn carried_tables(
        data: &[u8],
        base: usize,
        block_end: usize,
        literals: &[u8],
        sequences: &[CompressSeq],
        params: crate::compress::params::CParams,
    ) -> (Option<PrevHufTable>, FseEntropy) {
        let mut body = Vec::new();
        let mut entropy = crate::workspace::EntropyScratch::default();
        let mut seq_scratch = crate::workspace::SequenceScratch::default();
        let section = encode_compressed_body(
            &data[base..block_end],
            literals,
            sequences,
            &mut body,
            EncodeBodyCtx {
                params,
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: 131_072,
                entropy: &mut entropy,
                sequences: &mut seq_scratch,
            },
        )
        .unwrap();
        let mut fse = FseEntropy::default();
        if let Some(next) = section.next_fse {
            fse = next;
            demote_offcode_repeat_mode(&mut fse);
        }
        (
            section.fresh_table.map(|table| PrevHufTable {
                table,
                repeat_mode: RepeatMode::Check,
            }),
            fse,
        )
    }

    /// Init state with offsets far beyond the window, forcing the init clamp.
    /// Block: single block starting at 0.
    fn clamped_shared(offset: [u32; 2]) -> super::DoubleFastShared {
        let mut shared = super::DoubleFastShared::default();
        shared.offset[0] = offset[0];
        shared.offset[1] = offset[1];
        shared
    }

    /// Block clamped at init with a plain match found: `_cleanup` rotation must
    /// move the saved `offset_1` into `offsetSaved2` (C zstd_double_fast.c:241-251).
    #[test]
    fn rotation_of_saved_offsets_after_clamped_init_match() {
        let n = 8192usize;
        let data = repeat_data(n);
        let params = params_for_level_and_size(
            3,
            n as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = clamped_shared([5000, 3000]);
        let (_out_literals, _out_sequences) =
            run_block(&data, 0, data.len(), &params, 131_072usize, &mut shared);
        // After _cleanup rotation: saved1 (5000) must have been rotated into
        // saved2, replacing the clamped offset_2 (3000).
        assert_eq!(shared.offset_saved[0], 5000, "saved offset_1 must survive");
        assert_eq!(
            shared.offset_saved[1], 5000,
            "offsetSaved2 must be rotated from offsetSaved1 when offset_1 became valid (C _cleanup)"
        );
    }

    /// Saved offsets are block-local (C init seeds them with 0). A previous
    /// block's clamped saved offset must NOT leak into the next block's rotation.
    #[test]
    fn saved_offsets_do_not_leak_across_blocks() {
        let n = 8192usize;
        let data = repeat_data(n);
        let params = params_for_level_and_size(
            3,
            n as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        // Block 1: clamped offset_1, no sequences emitted (no matches at pos 0
        // because the block starts at 0 and max_rep is 1).
        let mut shared = clamped_shared([5000, 3000]);
        // Block 1: clamped offsets; data = repeat_data repeats 1KB patterns, so it
        // finds a match (this block is raw-fallback-safe: we don't care about compression).
        let (_out_literals, _out_sequences) =
            run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
        assert!(
            shared.offset_saved[0] > 0,
            "block 1 must have saved its clamped offset_1 (test scenario invalid)"
        );
        // Block 2: genuine continuation (block_start=4096) with offsets 0 at init —
        // no clamp, no matches from the next 4096 bytes.
        shared.offset[0] = 0;
        shared.offset[1] = 0;
        let mut block2_shared = shared;
        let (_out_literals, _out_sequences) =
            run_block(&data, 4096, 8192, &params, 131_072usize, &mut block2_shared);
        assert_eq!(
            block2_shared.offset_saved[0], 0,
            "previous block\'s saved offset must not leak into block 2's init"
        );
    }

    /// The probe in `finish_block` must not advance the retained history for
    /// an RLE block: `finish_compressed` promotes a non-first all-identical
    /// block with a small encoded section to RLE and resets `dRep` to its
    /// original value (C `zstd_compress.c:4102-4133`). The all-`A` second
    /// block emits a plain sequence that would advance `dRep` if it were
    /// compressed, so the history must stay at the post-first-block value.
    #[test]
    fn probe_does_not_advance_history_on_rle_block() {
        let mut data = repeat_data(4096);
        data.extend_from_slice(&[b'A'; 1000]);
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared::default();
        run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
        let before = shared.offset;
        let (_literals, sequences) =
            run_block(&data, 4096, 5096, &params, 131_072usize, &mut shared);
        assert!(
            !sequences.is_empty(),
            "RLE fixture must emit a sequence that would advance dRep if compressed"
        );
        assert_eq!(
            shared.offset[..2],
            before[..2],
            "RLE block must reset dRep to its original value, not advance it"
        );
    }

    /// The probe in `finish_block` must not advance the retained history for
    /// a raw-fallback block: `finish_compressed` emits raw when the encoded
    /// section does not beat `data.len() - min_gain`, and `encode_compressed_body`
    /// still returns `Ok` via `raw_fallback_section`. The fixture has one
    /// plain match (offset 400) amid otherwise incompressible bytes, so a
    /// compressed classification would advance `dRep` away from the initial
    /// `REP_START` history.
    #[test]
    fn probe_does_not_advance_history_on_raw_block() {
        let mut data = Vec::new();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..2000 {
            state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
            data.push(u8::try_from((state >> 32) & 0xff).unwrap());
        }
        let chunk = data[100..132].to_vec();
        data[500..532].copy_from_slice(&chunk);
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared::default();
        let (_literals, sequences) =
            run_block(&data, 0, data.len(), &params, 131_072usize, &mut shared);
        assert!(
            !sequences.is_empty(),
            "raw fixture must emit a sequence that would advance dRep if compressed"
        );
        assert_eq!(
            shared.offset[..2],
            REP_START[..2],
            "raw block must reset dRep to its original value, not advance it"
        );
    }

    /// `first_block` is per-block, not per-segment: a later segment of the
    /// first block (starting at `block_start != prefix_len`) must still be
    /// `first_block`, so the RLE promotion suppression applies. The all-`A`
    /// segment below would be classified as RLE (history kept) under the old
    /// `block_start == prefix_len` proxy; with `first_block = true` it is
    /// compressed and history advances to `dRep`.
    #[test]
    fn probe_treats_later_segment_of_first_block_as_first() {
        let mut data = repeat_data(4096);
        data.extend_from_slice(&[b'A'; 1000]);
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared::default();
        run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
        let before = shared.offset;
        let (_literals, sequences) = run_block_explicit(
            &data,
            4096,
            5096,
            &params,
            131_072usize,
            &mut shared,
            None,
            &FseEntropy::default(),
            true,
        );
        assert!(
            !sequences.is_empty(),
            "first-block segment fixture must emit a sequence that would advance dRep if compressed"
        );
        assert_ne!(
            shared.offset[..2],
            before[..2],
            "later segment of the first block must be first_block: RLE suppression applies, so history advances"
        );
    }

    /// The probe must use the entropy tables `finish_compressed` would use
    /// for the next block, not `None`/`default`: a carried Huffman table
    /// (`Check`) makes the second block's encoding reuse the table
    /// (no fresh tree header), so its section beats `data.len() - min_gain`
    /// while the `None`/`default` probe falls back to raw
    /// (`section.size = 509 >= 512 - min_gain`). The plain match in the
    /// second block would advance `dRep` to `[400, 2636]` if compressed,
    /// so the history must advance only when the real tables are used.
    #[test]
    fn probe_uses_carried_entropy_tables_to_advance_history() {
        // First block: 50% 'A' / 50% random (full range), so literals are
        // skewed enough to build a fresh Huffman table covering all symbols.
        let mut data = Vec::new();
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..8192 {
            state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
            if state.is_multiple_of(2) {
                data.push(b'A');
            } else {
                data.push(u8::try_from((state >> 32) & 0xff).unwrap());
            }
        }
        // Second block: 500 bytes, 20% 'A', plus a 12-byte repeat of
        // bytes 100..112 (a plain match at offset 400).
        let mut second = Vec::new();
        for i in 0..500usize {
            state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
            if i.is_multiple_of(5) {
                second.push(b'A');
            } else {
                second.push(u8::try_from((state >> 32) & 0xff).unwrap());
            }
        }
        let chunk = second[100..112].to_vec();
        second.extend_from_slice(&chunk);
        data.extend_from_slice(&second);
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            None,
            0,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared::default();
        let (literals, sequences) = run_block(&data, 0, 8192, &params, 131_072usize, &mut shared);
        let (prev_huf, prev_fse) = carried_tables(&data, 0, 8192, &literals, &sequences, params);
        assert_eq!(
            prev_huf.as_ref().map(|p| p.repeat_mode),
            Some(RepeatMode::Check),
            "fixture must carry a fresh Huffman table (Check)"
        );
        let before = shared.offset;

        let mut default_shared = shared;
        let (_lit, seqs) = run_block_explicit(
            &data,
            8192,
            8192 + 512,
            &params,
            131_072usize,
            &mut default_shared,
            None,
            &FseEntropy::default(),
            false,
        );
        assert!(
            !seqs.is_empty(),
            "fixture must emit a plain match that would advance dRep if compressed"
        );
        assert_eq!(
            default_shared.offset[..2],
            before[..2],
            "with None/default tables the probe must classify the block as raw and keep history"
        );

        let mut real_shared = shared;
        let (_lit, seqs) = run_block_explicit(
            &data,
            8192,
            8192 + 512,
            &params,
            131_072usize,
            &mut real_shared,
            prev_huf.as_ref(),
            &prev_fse,
            false,
        );
        assert!(
            !seqs.is_empty(),
            "fixture must emit a plain match that would advance dRep if compressed"
        );
        assert_ne!(
            real_shared.offset[..2],
            before[..2],
            "with the carried tables the probe must classify the block as compressed and advance history"
        );
        assert_eq!(
            real_shared.offset[0], 400,
            "compressed block must advance dRep to the plain match offset"
        );
    }

    /// Replays the sequences emitted for one block with the C reference's
    /// `ZSTD_updateRep` rule (`zstd_compress_internal.h`), producing the
    /// decode-simulated rep history the decoder would reconstruct at the end
    /// of the block. This is what `ZSTD_seqStore_resolveOffCodes` does
    /// before handing the history to the next block.
    fn simulate_decode_history(sequences: &[CompressSeq], p: &mut RepStartType) {
        for seq in sequences {
            crate::compress::sequences::update_rep(
                p,
                seq.off_base,
                u32::from(seq.literals_length == 0),
            );
        }
    }

    /// Computes `(savings_delta, compressed)` for a block, mirroring the real frame flow:
    /// on an encoding failure the real encoder falls back to a raw block, which carries
    /// the literal bytes unchanged and updates no rep history (the decoder never decodes
    /// a raw block, so the decode-simulated history is unchanged). Savings then is -3.
    struct SavingsCtx<'a> {
        data: &'a [u8],
        base: usize,
        block_end: usize,
        literals: &'a [u8],
        sequences: &'a [CompressSeq],
        params: crate::compress::params::CParams,
        block_size: usize,
        block_size_max: usize,
    }

    fn block_savings_delta(ctx: &SavingsCtx<'_>) -> (isize, bool) {
        let mut body = Vec::new();
        let mut entropy = crate::workspace::EntropyScratch::default();
        let mut sequences_scratch = crate::workspace::SequenceScratch::default();
        let body_ctx = EncodeBodyCtx {
            params: ctx.params,
            prev_huf: None,
            prev_fse: &FseEntropy::default(),
            max_block_size: ctx.block_size_max,
            entropy: &mut entropy,
            sequences: &mut sequences_scratch,
        };
        match encode_compressed_body(
            &ctx.data[ctx.base..ctx.block_end],
            ctx.literals,
            ctx.sequences,
            &mut body,
            body_ctx,
        ) {
            Ok(section) => (
                ctx.block_size.cast_signed() - (section.size.cast_signed() + 3),
                true,
            ),
            Err(_) => (-3isize, false),
        }
    }

    /// Per-block record from the 2 MiB/level-3 scenario driver.
    struct ScenarioBlock {
        index: usize,
        compressed: bool,
        repcodes: usize,
        plain: usize,
        shared: [u32; 2],
        decode_sim: [u32; 2],
    }

    /// Runs the 2 MiB/level-3 savings scenario (no raw fallback short-circuit)
    /// and returns a record per block.
    fn run_savings_scenario() -> Vec<ScenarioBlock> {
        let n = 2 * 1024 * 1024usize;
        let data = text_data(n);
        let params =
            params_for_level_and_size(3, n as u64, None, None, 0, ParamOverrides::default())
                .unwrap();
        let block_size_max = max_block_size(&params, 131_072usize);

        let mut shared = super::DoubleFastShared::default();
        let mut rep_dec = REP_START;
        let mut savings = 0isize;
        let mut base = 0usize;
        let mut block_index = 0usize;
        let mut blocks = Vec::new();
        while base < n {
            let rest = &data[base..];
            let block_size =
                optimal_block_size(rest, block_size_max, params.strategy, savings).unwrap();
            let block_end = base + block_size;
            let (literals, sequences) =
                run_block(&data, base, block_end, &params, block_size_max, &mut shared);
            let (savings_delta, compressed) = block_savings_delta(&SavingsCtx {
                data: &data,
                base,
                block_end,
                literals: &literals,
                sequences: &sequences,
                params,
                block_size,
                block_size_max,
            });
            savings += savings_delta;
            let repcodes = sequences.iter().filter(|s| s.off_base < 4).count();
            let plain = sequences.len() - repcodes;
            if compressed {
                simulate_decode_history(&sequences, &mut rep_dec);
            }
            blocks.push(ScenarioBlock {
                index: block_index,
                compressed,
                repcodes,
                plain,
                shared: shared.rep_history(),
                decode_sim: [rep_dec[0], rep_dec[1]],
            });
            base = block_end;
            block_index += 1;
        }
        blocks
    }

    /// Component of the bug: the first raw-fallback block carries REPCODE1
    /// sequences that the decoder never decodes. The shared history (raw matcher
    /// intent) handed to block N+1 must equal the decode-simulated history retained
    /// from the last compressed block. Today it does not — the matcher keeps the
    /// stale raw history. The 2 MiB/level-3 fixture no longer reaches a raw-fallback
    /// block (the RLE-literals fix removed the invalid-table errors), so the fallback
    /// branch is exercised indirectly through `cross_block_rep_history_matches_decode_simulation`;
    /// this test keeps the raw-fallback invariant for any such block that may appear.
    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn repcode_resolution_diverges_from_matcher_intent_after_raw_fallback_block() {
        let blocks = run_savings_scenario();
        let Some(block) = blocks.iter().find(|b| !b.compressed) else {
            // Expected since the RLE-literals fix: no raw-fallback block in this fixture.
            return;
        };
        assert!(
            block.repcodes > 0,
            "fallback block {} must contain REPCODE1 sequences (fixture invalid)",
            block.index
        );
        assert_eq!(
            block.shared, block.decode_sim,
            "block {}: raw matcher intent=(offset={:?}) vs decode-sim={:?}",
            block.index, block.shared, block.decode_sim,
        );
    }

    /// Bug 3.4.1 root cause: the cross-block rep history passed to block N+1
    /// (`shared.offset_1`/`offset_2`) is NOT the decode-simulated history the
    /// decoder would reconstruct from block N's sequences. After each block it
    /// must equal the history the decoder reconstructs from scratch.
    ///
    /// Reproduces the exact scenario: 2 MiB compressible text at level 3.
    /// Both tests here fail today: the raw-fallback block emits REPCODE1 sequences
    /// the decoder never decodes, so the stale raw history is carried forward.
    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn cross_block_rep_history_matches_decode_simulation() {
        let blocks = run_savings_scenario();
        let mut mismatches = Vec::new();
        let mut raw_fallback_repcodes: Vec<(usize, usize, usize)> = Vec::new();
        for block in &blocks {
            if block.shared != block.decode_sim {
                // Raw fallback: the decoder never decodes this block, so the
                // decode-simulated history is unchanged — while the matcher still
                // advanced the shared history with this block's sequences (a
                // REPCODE1 emission included).
                mismatches.push((block.index, block.shared, block.decode_sim));
            }
            if !block.compressed && block.repcodes > 0 {
                raw_fallback_repcodes.push((block.index, block.repcodes, block.plain));
            }
        }
        let detail = mismatches
            .iter()
            .map(|(i, s, d)| format!("block {i}: raw shared={s:?} vs decode-sim={d:?})"))
            .collect::<Vec<_>>()
            .join("; ");
        let fallback_detail = raw_fallback_repcodes
            .iter()
            .map(|(i, r, p)| format!("block {i} raw fallback ({r} REPCODE1 + {p} plain sequences by matcher, never decoded)"))
            .collect::<Vec<_>>()
            .join("; ");
        assert!(
            mismatches.is_empty(),
            "cross-block rep history diverged from decode simulation: {detail}\n{fallback_detail}"
        );
    }

    /// L2 regression test: the double-fast matcher never writes rep[2] (C
    /// `zstd_double_fast.c` `_cleanup`: `rep[0]`/`rep[1]` only), and the
    /// single-block path (`ZSTD_compressSeqStore_singleBlock`, no splits) never
    /// calls `resolveOffCodes`, so the inherited rep[2] (repStartValue[2] = 8)
    /// is carried unchanged into every subsequent block. Today rustdz decode-simulates
    /// rep[2] (`d_rep[2]`) and carries it forward — a latent divergence from C.
    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn rep2_remains_inherited_across_blocks() {
        let n = 2 * 1024 * 1024usize;
        let data = text_data(n);
        let params =
            params_for_level_and_size(3, n as u64, None, None, 0, ParamOverrides::default())
                .unwrap();
        let block_size_max = max_block_size(&params, 131_072usize);

        let mut shared = super::DoubleFastShared::default();
        let mut savings = 0isize;
        let mut block_index = 0usize;
        let mut base = 0usize;
        while base < n {
            let rest = &data[base..];
            let block_size =
                optimal_block_size(rest, block_size_max, params.strategy, savings).unwrap();
            let block_end = base + block_size;
            let (literals, sequences) =
                run_block(&data, base, block_end, &params, block_size_max, &mut shared);
            let mut body = Vec::new();
            let mut entropy2 = crate::workspace::EntropyScratch::default();
            let mut sequences_scratch2 = crate::workspace::SequenceScratch::default();
            let body_ctx2 = EncodeBodyCtx {
                params,
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: block_size_max,
                entropy: &mut entropy2,
                sequences: &mut sequences_scratch2,
            };
            let compressed = encode_compressed_body(
                &data[base..block_end],
                &literals,
                &sequences,
                &mut body,
                body_ctx2,
            )
            .is_ok();
            assert_eq!(
                shared.offset[2], 8,
                "block {block_index} (compressed={compressed}): rep[2] must stay the inherited 8, got {}",
                shared.offset[2]
            );
            let savings_delta = if compressed {
                block_size.cast_signed() - (body.len().cast_signed() + 3)
            } else {
                -3isize
            };
            savings += savings_delta;
            base = block_end;
            block_index += 1;
        }
    }

    /// `AttachDict` dict fill must write tagged indices (C
    /// `ZSTD_writeTaggedIndex`): `hlog + 8` hash, bucket `>> 8`, low 8
    /// bits the tag, index in the high bits. Every stored position must
    /// round-trip through `dict_long_lookup` / `dict_small_lookup`, and
    /// flipping the stored tag must make the lookup reject it.
    #[test]
    fn attach_dict_fill_uses_tagged_encoding_and_lookup_round_trips() {
        let prefix_len = 256usize;
        let data: Vec<u8> = (0..prefix_len + 512)
            .map(|i| u8::try_from((i * 31 + 7) & 255).unwrap())
            .collect();
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            Some(Strategy::DFast),
            prefix_len as u64,
            ParamOverrides::default(),
        )
        .unwrap();
        let hlog_long = params.hash_log.get();
        let hlog_small = params.chain_log.get();
        let mls = params.min_match;

        let mut long_table = Vec::new();
        let mut small_table = Vec::new();
        let mut dict_long_table = Vec::new();
        let mut dict_small_table = Vec::new();
        let mut shared = super::DoubleFastShared::default();
        init_double_fast_state(
            &data,
            prefix_len,
            data.len(),
            prefix_len,
            true,
            &params,
            &mut long_table,
            &mut small_table,
            &mut dict_long_table,
            &mut dict_small_table,
            Some(&params),
            true,
            &mut shared,
        )
        .unwrap();

        assert_eq!(dict_long_table.len(), 1usize << hlog_long);
        assert_eq!(dict_small_table.len(), 1usize << hlog_small);
        assert!(dict_long_table.iter().any(|&entry| entry != 0));
        assert!(dict_small_table.iter().any(|&entry| entry != 0));

        for (bucket, &entry) in dict_long_table.iter().enumerate() {
            if entry == 0 {
                continue;
            }
            let position = (entry >> 8) as usize;
            assert!(position < prefix_len);
            let full = hash_ptr(&data[position..], hlog_long + 8, MinMatch::MinMatch8);
            assert_eq!((full >> 8) as usize, bucket);
            assert_eq!(full & 255, entry & 255);
            let u64_le = u64::from_le_bytes(data[position..position + 8].try_into().unwrap());
            assert_eq!(
                dict_long_lookup(&dict_long_table, u64_le, hlog_long),
                position
            );
        }
        for (bucket, &entry) in dict_small_table.iter().enumerate() {
            if entry == 0 {
                continue;
            }
            let position = (entry >> 8) as usize;
            assert!(position < prefix_len);
            assert_eq!(position % 3, 0);
            let full = hash_ptr(&data[position..], hlog_small + 8, mls);
            assert_eq!((full >> 8) as usize, bucket);
            assert_eq!(full & 255, entry & 255);
            let u64_le = u64::from_le_bytes(data[position..position + 8].try_into().unwrap());
            let u32_le = u32::from_le_bytes(data[position..position + 4].try_into().unwrap());
            assert_eq!(
                dict_small_lookup(&dict_small_table, u64_le, u32_le, mls, hlog_small),
                position
            );
        }

        // Tag rejection: flipping the low tag bit of a stored entry must
        // make the lookup for its position return 0.
        let mut flipped_long = dict_long_table.clone();
        let first_long = flipped_long.iter().position(|&entry| entry != 0).unwrap();
        let position = (flipped_long[first_long] >> 8) as usize;
        flipped_long[first_long] ^= 1;
        let u64_le = u64::from_le_bytes(data[position..position + 8].try_into().unwrap());
        assert_eq!(dict_long_lookup(&flipped_long, u64_le, hlog_long), 0);

        let mut flipped_small = dict_small_table.clone();
        let first_small = flipped_small.iter().position(|&entry| entry != 0).unwrap();
        let position = (flipped_small[first_small] >> 8) as usize;
        flipped_small[first_small] ^= 1;
        let u64_le = u64::from_le_bytes(data[position..position + 8].try_into().unwrap());
        let u32_le = u32::from_le_bytes(data[position..position + 4].try_into().unwrap());
        assert_eq!(
            dict_small_lookup(&flipped_small, u64_le, u32_le, mls, hlog_small),
            0
        );
    }

    /// Runs one attach (`dictMatchState`) block with a pre-initialized shared
    /// state, so the preset rep offsets are preserved (the dict tables are
    /// resized but not filled — repcode checks do not need them).
    fn run_block_attach(
        data: &[u8],
        base: usize,
        block_end: usize,
        params: &crate::compress::params::CParams,
        shared: &mut super::DoubleFastShared,
    ) -> (Vec<u8>, Vec<CompressSeq>) {
        let mut entropy = crate::workspace::EntropyScratch::default();
        let mut seq_scratch = crate::workspace::SequenceScratch::default();
        let mut long_table = Vec::new();
        let mut small_table = Vec::new();
        let mut dict_long_table = Vec::new();
        let mut dict_small_table = Vec::new();
        let mut probe_body = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        super::double_fast_sequences(
            super::DoubleFastSegmentInput {
                data,
                block_start: base,
                block_end,
                prefix_len: base,
                params,
                long_table: &mut long_table,
                small_table: &mut small_table,
                shared,
                max_block_size: 131_072,
                entropy: &mut entropy,
                seq_scratch: &mut seq_scratch,
                probe_body: &mut probe_body,
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                first_block: true,
                dict_prefix: true,
                attach: true,
                dict_params: Some(*params),
                dict_long_table: &mut dict_long_table,
                dict_small_table: &mut dict_small_table,
            },
            &mut literals,
            &mut sequences,
        )
        .unwrap();
        (literals, sequences)
    }

    /// In attach mode C `ZSTD_index_overlap_check` rejects a repcode whose
    /// target lies in the last 4 bytes of the dictionary: the 4-byte read at
    /// the target would cross into the non-contiguous input buffer. The Rust
    /// merged window is contiguous, so without the guard a repcode target at
    /// `prefix_len - 2` (all `A`) would emit a REPCODE1 sequence instead of
    /// continuing the search.
    #[test]
    fn attach_repcode_target_in_dict_tail_is_rejected() {
        let data = vec![b'A'; 512];
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            Some(Strategy::DFast),
            256u64,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared {
            offset: [3, 1, 8],
            offset_saved: [0, 0],
            initialized: true,
        };
        // ip = 256, offset_1 = 3 => repcode target = 256 + 1 - 3 = 254,
        // two bytes before the dictionary end.
        let (_literals, sequences) = run_block_attach(&data, 256, 512, &params, &mut shared);
        assert!(!sequences.is_empty(), "fixture must emit a sequence");
        assert!(
            sequences[0].off_base >= 4,
            "dict-tail repcode must be rejected (C overlap check); first sequence must be a plain match, got off_base={}",
            sequences[0].off_base
        );
    }

    /// The immediate repcode drain in `finish_match` uses the same dict-tail
    /// guard as `check_repcode`: a target in the last 4 bytes of the
    /// dictionary must not emit a REPCODE1 sequence.
    #[test]
    fn finish_match_immediate_repcode_target_in_dict_tail_is_rejected() {
        let data = vec![b'A'; 512];
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            Some(Strategy::DFast),
            256u64,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut hash_long = vec![0u32; 1usize << params.hash_log.get()];
        let mut hash_small = vec![0u32; 1usize << params.chain_log.get()];
        let mut dict_long = vec![0u32; 1usize << params.hash_log.get()];
        let mut dict_small = vec![0u32; 1usize << params.chain_log.get()];
        let mut state = super::DoubleFastState {
            data: &data,
            hash_long: &mut hash_long,
            hash_small: &mut hash_small,
            anchor: 256,
            // offset_2 = 4: ip = 258 => target = 258 - 4 = 254 (dict tail).
            offset: [1, 4],
            offset_saved: [0, 0],
            hlog_long: params.hash_log.get(),
            hlog_small: params.chain_log.get(),
            mls: params.min_match,
            iend: 512,
            ilimit: 504,
            prefix_len: 256,
            dict_valid: true,
            attach: true,
            dict_hlog_long: params.hash_log.get(),
            dict_hlog_small: params.chain_log.get(),
            dict_long: &mut dict_long,
            dict_small: &mut dict_small,
        };
        let mut sequences = Vec::new();
        state.finish_match(&mut sequences, 256, 258).unwrap();
        assert_eq!(
            sequences,
            [],
            "dict-tail immediate repcode must be rejected"
        );
    }

    /// Boundary case: a repcode target exactly 4 bytes before the dictionary
    /// end (`target + 4 == prefix_len`) passes the C overlap check, so the
    /// repcode is accepted. Pins the guard's inclusivity.
    #[test]
    fn attach_repcode_target_at_dict_end_minus_four_is_accepted() {
        let data = vec![b'A'; 512];
        let params = params_for_level_and_size(
            3,
            data.len() as u64,
            Some(NonZeroU8::new(13).unwrap()),
            Some(Strategy::DFast),
            256u64,
            ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared {
            offset: [5, 1, 8],
            offset_saved: [0, 0],
            initialized: true,
        };
        // ip = 256, offset_1 = 5 => repcode target = 256 + 1 - 5 = 252.
        let (_literals, sequences) = run_block_attach(&data, 256, 512, &params, &mut shared);
        assert_eq!(
            sequences.len(),
            1,
            "fixture must emit exactly one repcode sequence"
        );
        assert_eq!(
            sequences[0].off_base, 1,
            "target at prefix_len - 4 must emit REPCODE1"
        );
        assert_eq!(sequences[0].literals_length, 1);
    }
}

#[cfg(test)]
mod tests_orig {
    use super::run_block;
    use crate::compress::params::params_for_level_and_size;
    use crate::parameters::Strategy;
    use std::num::NonZeroU8;

    #[test]
    fn seq_count_fixture_like() {
        let n = 131_072usize;
        let buf = crate::compress::parity_fixtures::fill_deterministic(n);
        let params = params_for_level_and_size(
            3,
            n as u64,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            crate::compress::params::ParamOverrides::default(),
        )
        .unwrap();
        let mut shared = super::DoubleFastShared::default();
        let (lit, seq) = run_block(&buf, 0, buf.len(), &params, 131_072usize, &mut shared);
        assert_eq!(params.strategy, Strategy::DFast);
        // Mirrors C `ZSTD_compressBlock_doubleFast_noDict_generic` output on
        // the identical splitmix64-derived block (see zstd_double_fast.c).
        assert_eq!(seq.len(), 31);
        assert_eq!(seq[0].literals_length, 4096);
        assert_eq!(seq[0].off_base, 4099);
        assert_eq!(seq[0].match_length, 4092);
        for s in seq.iter().skip(1) {
            assert_eq!(s.literals_length, 1);
            assert_eq!(s.off_base, 1); // REPCODE1
            assert_eq!(s.match_length, 4095);
        }
        assert_eq!(lit.len(), 4096 + 30 + 4);
    }
}
