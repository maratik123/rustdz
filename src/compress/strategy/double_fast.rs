//! Double-fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_doubleFast_noDict_generic` (`zstd_double_fast.c`,
//! `ZSTD_dfast = 2`).
//!
//! Unlike the fast path, the double-fast path searches two positions per
//! iteration (ip and ip1), uses `kStepIncr = 1 << kSearchStrength` (256) and
//! two hash tables (long: hashLog / 8 bytes; small: chainLog / minMatch). No
//! chain table. It returns sequences carrying the raw C `offBase` values
//! (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::common::{count_match, read_le32, read_le64};
use crate::error::Error;

use crate::compress::block::{EncodeBodyCtx, encode_compressed_body};
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::CParams;
use crate::compress::sequences::{CompressSeq, FseEntropy, resolve_off_codes};

const HASH_READ_SIZE: usize = 8;
const K_STEP_INCR: usize = 1 << 8; // 1 << kSearchStrength (kSearchStrength = 8)

fn hash_long(data: &[u8], index: usize, hlog: u32) -> usize {
    usize::try_from(hash_ptr(&data[index..], hlog, 8)).unwrap_or(0)
}

fn hash_small(data: &[u8], index: usize, hlog: u32, mls: u32) -> usize {
    usize::try_from(hash_ptr(&data[index..], hlog, mls)).unwrap_or(0)
}

/// Shared, frame-level double-fast state. The C reference keeps the hash
/// tables and repcodes in the match state across blocks within a frame, so a
/// match may point back into a previous block of the same frame.
pub(crate) struct DoubleFastShared {
    hash_long: Vec<u32>,
    hash_small: Vec<u32>,
    offset_1: u32,
    offset_2: u32,
    offset_3: u32,
    offset_saved1: u32,
    offset_saved2: u32,
    initialized: bool,
}

impl DoubleFastShared {
    /// The rep history handed to the next block (raw offsets as stored by the matcher).
    #[cfg(test)]
    pub(crate) const fn rep_history(&self) -> (u32, u32) {
        (self.offset_1, self.offset_2)
    }
}

impl DoubleFastShared {
    pub(crate) fn new(hlog_long: u32, hlog_small: u32) -> Self {
        Self {
            hash_long: vec![0u32; 1usize << hlog_long],
            hash_small: vec![0u32; 1usize << hlog_small],
            offset_1: 1, // repStartValue[0]
            offset_2: 4, // repStartValue[1]
            offset_3: 8, // repStartValue[2]
            offset_saved1: 0,
            offset_saved2: 0,
            initialized: false,
        }
    }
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
}

struct DoubleFastState<'a> {
    data: &'a [u8],
    hash_long: &'a mut Vec<u32>,
    hash_small: &'a mut Vec<u32>,
    anchor: usize,
    offset_1: u32,
    offset_2: u32,
    offset_saved1: u32,
    offset_saved2: u32,
    hlog_long: u32,
    hlog_small: u32,
    mls: u32,
    iend: usize,
    ilimit: usize,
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
        self.hash_long[hash_long(self.data, index_to_insert, self.hlog_long)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 1 {
            self.hash_long[hash_long(self.data, ip - 2, self.hlog_long)] =
                u32::try_from(ip - 2).map_err(|_| Error::InvalidBlock)?;
        }
        self.hash_small[hash_small(self.data, index_to_insert, self.hlog_small, self.mls)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 0 {
            self.hash_small[hash_small(self.data, ip - 1, self.hlog_small, self.mls)] =
                u32::try_from(ip - 1).map_err(|_| Error::InvalidBlock)?;
        }
        // Immediate repcode drain
        while ip <= self.ilimit
            && self.offset_2 > 0
            && read_le32(self.data, ip) == read_le32(self.data, ip - self.offset_2 as usize)
        {
            let r_length = count_match(
                self.data,
                ip + 4,
                ip + 4 - self.offset_2 as usize,
                self.iend,
            ) + 4;
            std::mem::swap(&mut self.offset_2, &mut self.offset_1);
            self.hash_small[hash_small(self.data, ip, self.hlog_small, self.mls)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            self.hash_long[hash_long(self.data, ip, self.hlog_long)] =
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

    /// Repcode check (`offset_1`): emit a `REPCODE1` match.
    fn check_repcode(
        &mut self,
        sequences: &mut Vec<CompressSeq>,
        literals: &mut Vec<u8>,
        data: &[u8],
        ip: &mut usize,
        curr: usize,
    ) -> Result<bool, Error> {
        if self.offset_1 > 0
            && read_le32(data, *ip + 1 - self.offset_1 as usize) == read_le32(data, *ip + 1)
        {
            let m_length = count_match(
                data,
                *ip + 1 + 4,
                *ip + 1 + 4 - self.offset_1 as usize,
                self.iend,
            ) + 4;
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
    ) -> Result<bool, Error> {
        let data = self.data;
        if long_idx0 > ctx.prefix_start && read_le64(data, long_idx0) == read_le64(data, *ctx.ip) {
            let mut m_length = count_match(data, *ctx.ip + 8, long_idx0 + 8, self.iend) + 8;
            let offset = u32::try_from(*ctx.ip - long_idx0).map_err(|_| Error::InvalidBlock)?;
            let mut match_pos = long_idx0;
            let mut ip_e = *ctx.ip;
            while ip_e > self.anchor
                && match_pos > ctx.prefix_start
                && data[ip_e - 1] == data[match_pos - 1]
            {
                ip_e -= 1;
                match_pos -= 1;
                m_length += 1;
            }
            *ctx.ip = ip_e;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?; // OFFSET_TO_OFFBASE
            self.offset_2 = self.offset_1;
            self.offset_1 = offset;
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

    /// Second matchFound: short-hash match (with optional long-hash prefix extension).
    fn check_short_match(
        &mut self,
        ctx: &mut MatchSearchCtx<'_>,
        small_idx0: usize,
        idx_l1: usize,
    ) -> Result<bool, Error> {
        let data = self.data;
        if small_idx0 > ctx.prefix_start && read_le32(data, small_idx0) == read_le32(data, *ctx.ip)
        {
            let mut m_length = count_match(data, *ctx.ip + 4, small_idx0 + 4, self.iend) + 4;
            let mut offset =
                u32::try_from(*ctx.ip - small_idx0).map_err(|_| Error::InvalidBlock)?;
            let mut match_pos = small_idx0;
            let mut ip_e = *ctx.ip;
            let ip1 = ctx.ip1;

            if idx_l1 > ctx.prefix_start && read_le64(data, idx_l1) == read_le64(data, ip1) {
                let l1_len = count_match(data, ip1 + 8, idx_l1 + 8, self.iend) + 8;
                if l1_len > m_length {
                    ip_e = ip1;
                    m_length = l1_len;
                    offset = u32::try_from(ip_e - idx_l1).map_err(|_| Error::InvalidBlock)?;
                    match_pos = idx_l1;
                }
            }

            while ip_e > self.anchor
                && match_pos > ctx.prefix_start
                && data[ip_e - 1] == data[match_pos - 1]
            {
                ip_e -= 1;
                match_pos -= 1;
                m_length += 1;
            }

            *ctx.ip = ip_e;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?;
            self.offset_2 = self.offset_1;
            self.offset_1 = offset;
            if ctx.step < 4 {
                self.hash_long[ctx.hl1] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
            }
            self.anchor = *ctx.ip + m_length;
            *ctx.ip = self.anchor;
            self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
            *ctx.ip = self.anchor;
            return Ok(true);
        }
        Ok(false)
    }
}

/// Job-level initialization (once per job). Non-first MT jobs (prefix loaded)
/// mirror the C reference worker path: rep=[0,0,0] (`ZSTD_invalidateRepCodes`),
/// forceMaxWindow=true (loadedDictEnd=0, no ext-dict semantics),
/// deterministicRefPrefix=0 (prefix treated as raw content). Only the
/// no-prefix case keeps the repStartValue seeding from `new`.
fn init_job_state(
    shared: &mut DoubleFastShared,
    data: &[u8],
    hlog_long: u32,
    hlog_small: u32,
    mls: u32,
    prefix_len: usize,
) -> Result<(), Error> {
    if shared.initialized {
        return Ok(());
    }
    if prefix_len > 0 {
        shared.offset_1 = 0;
        shared.offset_2 = 0;
        shared.offset_3 = 0;
        // Seed the hash tables with prefix positions (C fill loop,
        // `ip + 2 <= iend`, dtlm=fast → extras skipped; iend =
        // prefix_len - HASH_READ_SIZE as `end - HASH_READ_SIZE`).
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mut ip = 0usize;
        while ip + 2 <= fi_end {
            let lg = hash_long(data, ip, hlog_long);
            let ls = hash_small(data, ip, hlog_small, mls);
            shared.hash_long[lg] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            shared.hash_small[ls] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            ip += 3;
        }
    }
    shared.initialized = true;
    Ok(())
}

/// C `_cleanup` rotation on offsets (saved offsets move forward).
const fn cleanup_offsets(state: &mut DoubleFastState<'_>) {
    state.offset_saved2 = if state.offset_saved1 != 0 && state.offset_1 != 0 {
        state.offset_saved1
    } else {
        state.offset_saved2
    };
}

/// Mutable access to the retained history fields of a `DoubleFastShared` —
/// disjoint from the hash tables held by the matcher state.
#[expect(
    clippy::struct_field_names,
    reason = "mirrors the shared rep-history field naming"
)]
struct SharedUpdates<'a> {
    offset_1: &'a mut u32,
    offset_2: &'a mut u32,
    offset_3: &'a mut u32,
    offset_saved1: &'a mut u32,
    offset_saved2: &'a mut u32,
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
}

/// Finalizes the block: appends trailing literals, runs the decode-simulation
/// repair pass, mutates the retained history, and rotates saved offsets.
fn finish_block(
    state: &mut DoubleFastState<'_>,
    history: &mut SharedUpdates<'_>,
    ctx: &mut BlockEncodingCtx<'_>,
) {
    if state.anchor < ctx.iend {
        ctx.literals
            .extend_from_slice(&ctx.data[state.anchor..ctx.iend]);
    }
    // Decode simulation + repcode repair pass (C `ZSTD_seqStore_resolveOffCodes`):
    // replaces invalid repcodes in the seqStore with the compression-resolved
    // plain offsets, and yields the decode-simulated rep history (dRep) the
    // decoder would reconstruct from the emitted seqs.
    let initial_rep = [*history.offset_1, *history.offset_2, *history.offset_3];
    let d_rep = resolve_off_codes(ctx.sequences, initial_rep);
    // Only a compressed block mutates the retained history (C:
    // `ZSTD_compressSeqStore_singleBlock` resets dRep to dRepOriginal on raw/RLE
    // emission). The matcher doesn't know whether the caller will compress this
    // block, so it replays the exact same decision deterministically.
    let mut probe_body = Vec::new();
    let compressed = encode_compressed_body(
        &ctx.data[ctx.block_start..ctx.block_end],
        ctx.literals,
        ctx.sequences.to_vec(),
        &mut probe_body,
        &EncodeBodyCtx {
            params: ctx.params,
            prev_huf: None,
            prev_fse: &FseEntropy::default(),
            max_block_size: ctx.max_block_size,
        },
    )
    .is_ok();
    if compressed {
        *history.offset_1 = d_rep[0];
        *history.offset_2 = d_rep[1];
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
    *history.offset_saved1 = state.offset_saved1;
    *history.offset_saved2 = state.offset_saved2;
}

/// Clamps rep offsets beyond the window (C init); saves the overflow into saved1/2.
fn clamp_rep_offsets(
    state: &mut DoubleFastState<'_>,
    ip: usize,
    window_size: usize,
) -> Result<(), Error> {
    let window_low = ip.saturating_sub(window_size);
    let max_rep = ip - window_low;
    if state.offset_2 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        state.offset_saved2 = state.offset_2;
        state.offset_2 = 0;
    }
    if state.offset_1 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
        state.offset_saved1 = state.offset_1;
        state.offset_1 = 0;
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
    hlog_long: u32,
    prefix_start: usize,
) -> Result<(), Error> {
    'outer: loop {
        let mut step = 1usize;
        let mut next_step = *ip + K_STEP_INCR;
        let mut ip1 = *ip + step;
        if ip1 > state.ilimit {
            break 'outer;
        }

        let mut hl0 = hash_long(data, *ip, hlog_long);
        let mut long_idx0 = state.hash_long[hl0] as usize;

        loop {
            let hs0 = hash_small(data, *ip, state.hlog_small, state.mls);
            let small_idx0 = state.hash_small[hs0] as usize;
            let curr = *ip;

            let curr_u32 = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
            state.hash_long[hl0] = curr_u32;
            state.hash_small[hs0] = curr_u32;

            if state.check_repcode(sequences, literals, data, ip, curr)? {
                continue 'outer;
            }

            let hl1 = hash_long(data, ip1, hlog_long);

            let mut match_ctx = MatchSearchCtx {
                sequences,
                literals,
                ip,
                ip1,
                hl1,
                prefix_start,
                step,
                curr,
            };

            if state.check_long_match(&mut match_ctx, long_idx0)? {
                continue 'outer;
            }

            let idx_l1 = state.hash_long[hl1] as usize;

            let mut match_ctx = MatchSearchCtx {
                sequences,
                literals,
                ip,
                ip1,
                hl1,
                prefix_start,
                step,
                curr,
            };

            if state.check_short_match(&mut match_ctx, small_idx0, idx_l1)? {
                continue 'outer;
            }

            if ip1 >= next_step {
                step += 1;
                next_step += K_STEP_INCR;
            }
            *ip = ip1;
            ip1 += step;
            hl0 = hl1;
            long_idx0 = idx_l1;

            if ip1 > state.ilimit {
                break;
            }
        }
        break 'outer;
    }
    Ok(())
}

/// Runs the double-fast matchfinder on one block and returns `(literals, sequences)`.
pub(crate) fn double_fast_sequences(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    shared: &mut DoubleFastShared,
    max_block_size: usize,
    prefix_len: usize,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    if block_end <= block_start {
        return Ok((Vec::new(), Vec::new()));
    }

    let hlog_long = params.hash_log;
    let hlog_small = params.chain_log;
    let mls = params.min_match;
    let window_size = 1usize << params.window_log;

    init_job_state(shared, data, hlog_long, hlog_small, mls, prefix_len)?;

    let iend = block_end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);
    let prefix_start = iend.saturating_sub(window_size);

    let mut state = DoubleFastState {
        data,
        hash_long: &mut shared.hash_long,
        hash_small: &mut shared.hash_small,
        anchor: block_start,
        offset_1: shared.offset_1,
        offset_2: shared.offset_2,
        offset_saved1: 0,
        offset_saved2: 0,
        hlog_long,
        hlog_small,
        mls,
        iend,
        ilimit,
    };
    let mut ip = block_start;
    if ip == prefix_start {
        ip += 1;
    }
    clamp_rep_offsets(&mut state, ip, window_size)?;

    let mut literals = Vec::new();
    let mut sequences = Vec::new();

    run_outer(
        &mut state,
        &mut ip,
        &mut literals,
        &mut sequences,
        data,
        hlog_long,
        prefix_start,
    )?;

    let mut history = SharedUpdates {
        offset_1: &mut shared.offset_1,
        offset_2: &mut shared.offset_2,
        offset_3: &mut shared.offset_3,
        offset_saved1: &mut shared.offset_saved1,
        offset_saved2: &mut shared.offset_saved2,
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
            literals: &mut literals,
            sequences: &mut sequences,
        },
    );

    Ok((literals, sequences))
}

#[cfg(test)]
mod tests {
    use crate::compress::block::{EncodeBodyCtx, encode_compressed_body, max_block_size};
    use crate::compress::frame::optimal_block_size;
    use crate::compress::params::params_for_level_with_window;
    use crate::compress::sequences::{CompressSeq, FseEntropy};
    use crate::test_util::text_data;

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

    /// Init state with offsets far beyond the window, forcing the init clamp.
    /// Block: single block starting at 0.
    fn clamped_shared(
        params: &crate::compress::params::CParams,
        offset1: u32,
        offset2: u32,
    ) -> super::DoubleFastShared {
        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        shared.offset_1 = offset1;
        shared.offset_2 = offset2;
        shared
    }

    /// Block clamped at init with a plain match found: `_cleanup` rotation must
    /// move the saved `offset_1` into `offsetSaved2` (C zstd_double_fast.c:241-251).
    #[test]
    fn rotation_of_saved_offsets_after_clamped_init_match() {
        let n = 8192usize;
        let data = repeat_data(n);
        let params = params_for_level_with_window(3, n, 13).unwrap();
        let mut shared = clamped_shared(&params, 5000, 3000);
        let _ = super::double_fast_sequences(
            &data,
            0,
            data.len(),
            &params,
            &mut shared,
            131_072usize,
            0usize,
        )
        .unwrap();
        // After _cleanup rotation: saved1 (5000) must have been rotated into
        // saved2, replacing the clamped offset_2 (3000).
        assert_eq!(shared.offset_saved1, 5000, "saved offset_1 must survive");
        assert_eq!(
            shared.offset_saved2, 5000,
            "offsetSaved2 must be rotated from offsetSaved1 when offset_1 became valid (C _cleanup)"
        );
    }

    /// Saved offsets are block-local (C init seeds them with 0). A previous
    /// block's clamped saved offset must NOT leak into the next block's rotation.
    #[test]
    fn saved_offsets_do_not_leak_across_blocks() {
        let n = 8192usize;
        let data = repeat_data(n);
        let params = params_for_level_with_window(3, n, 13).unwrap();
        // Block 1: clamped offset_1, no sequences emitted (no matches at pos 0
        // because the block starts at 0 and max_rep is 1).
        let mut shared = clamped_shared(&params, 5000, 3000);
        // Block 1: clamped offsets; data = repeat_data repeats 1KB patterns, so it
        // finds a match (this block is raw-fallback-safe: we don't care about compression).
        let _ = super::double_fast_sequences(
            &data,
            0,
            4096,
            &params,
            &mut shared,
            131_072usize,
            0usize,
        )
        .unwrap();
        assert!(
            shared.offset_saved1 > 0,
            "block 1 must have saved its clamped offset_1 (test scenario invalid)"
        );
        // Block 2: genuine continuation (block_start=4096) with offsets 0 at init —
        // no clamp, no matches from the next 4096 bytes.
        shared.offset_1 = 0;
        shared.offset_2 = 0;
        let mut block2_shared = shared;
        let _ = super::double_fast_sequences(
            &data,
            4096,
            8192,
            &params,
            &mut block2_shared,
            131_072usize,
            0usize,
        )
        .unwrap();
        assert_eq!(
            block2_shared.offset_saved1, 0,
            "previous block\'s saved offset must not leak into block 2's init"
        );
    }

    /// Replays the sequences emitted for one block with the C reference's
    /// `ZSTD_updateRep` rule (`zstd_compress_internal.h`), producing the
    /// decode-simulated rep history the decoder would reconstruct at the end
    /// of the block. This is what `ZSTD_seqStore_resolveOffCodes` does
    /// before handing the history to the next block.
    fn simulate_decode_history(
        sequences: &[CompressSeq],
        p0: u32,
        p1: u32,
        p2: u32,
    ) -> (u32, u32, u32) {
        let (mut r0, mut r1, mut r2) = (p0, p1, p2);
        for seq in sequences {
            let ll0 = u32::from(seq.literals_length == 0);
            let off_base = seq.off_base;
            if off_base >= 4 {
                r2 = r1;
                r1 = r0;
                r0 = off_base - 3;
            } else {
                let rep_code = off_base - 1 + ll0;
                if rep_code == 0 {
                    continue; // nothing to do
                }
                let current_offset = if rep_code == 3 {
                    r0.wrapping_sub(1)
                } else if rep_code == 1 {
                    r1
                } else {
                    r2 // rep_code == 2
                };
                r2 = if rep_code >= 2 { r1 } else { r2 };
                r1 = r0;
                r0 = current_offset;
            }
        }
        (r0, r1, r2)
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
        match encode_compressed_body(
            &ctx.data[ctx.base..ctx.block_end],
            ctx.literals,
            ctx.sequences.to_vec(),
            &mut body,
            &EncodeBodyCtx {
                params: ctx.params,
                prev_huf: None,
                prev_fse: &FseEntropy::default(),
                max_block_size: ctx.block_size_max,
            },
        ) {
            Ok(section) => (
                ctx.block_size.cast_signed() - (section.size.cast_signed() + 3),
                true,
            ),
            Err(_) => (-3isize, false),
        }
    }

    /// Replays the 2 MiB/level-3 scenario and returns the first raw-fallback
    /// block's index, the matcher's emitted sequences for that block, the raw
    /// shared history after the block, and the decode-simulated history
    /// retained from the last compressed block.
    ///
    /// Returns `None` when no block in the scenario falls back to raw. Since the
    /// RLE-literals fix, the 2 MiB/level-3 fixture no longer reaches a
    /// raw-fallback block (blocks 6/10/12 now compress normally).
    type RawFallbackBlock = (usize, Vec<CompressSeq>, (u32, u32), (u32, u32));

    fn first_raw_fallback_block() -> Option<RawFallbackBlock> {
        let n = 2 * 1024 * 1024usize;
        let data = text_data(n);
        let params = params_for_level_with_window(3, n, 0).unwrap();
        let block_size_max = max_block_size(&params, 131_072usize);

        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        let mut rep_dec = (1u32, 4u32, 8u32);
        let mut savings = 0isize;
        let mut block_index = 0usize;
        let mut base = 0usize;
        while base < n {
            let rest = &data[base..];
            let block_size = optimal_block_size(rest, block_size_max, params.strategy, savings);
            let block_end = base + block_size;
            let (literals, sequences) = super::double_fast_sequences(
                &data,
                base,
                block_end,
                &params,
                &mut shared,
                block_size_max,
                0usize,
            )
            .unwrap();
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
            if compressed {
                let (sim_p0, sim_p1, sim_p2) =
                    simulate_decode_history(&sequences, rep_dec.0, rep_dec.1, rep_dec.2);
                rep_dec = (sim_p0, sim_p1, sim_p2);
            } else {
                let (shared_p0, shared_p1) = shared.rep_history();
                return Some((
                    block_index,
                    sequences,
                    (shared_p0, shared_p1),
                    (rep_dec.0, rep_dec.1),
                ));
            }
            base = block_end;
            block_index += 1;
        }
        None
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
        let Some((block_index, sequences, shared, decode_sim)) = first_raw_fallback_block() else {
            // Expected since the RLE-literals fix: no raw-fallback block in this fixture.
            return;
        };
        let repcodes = sequences.iter().filter(|s| s.off_base < 4).count();
        assert!(
            repcodes > 0,
            "fallback block {block_index} must contain REPCODE1 sequences (fixture invalid)"
        );
        assert_eq!(
            (shared.0, shared.1),
            (decode_sim.0, decode_sim.1),
            "block {block_index}: raw matcher intent=(offset_1={}, offset_2={}) vs decode-sim=({},{})",
            shared.0,
            shared.1,
            decode_sim.0,
            decode_sim.1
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
        let n = 2 * 1024 * 1024usize;
        let data = text_data(n);
        let params = params_for_level_with_window(3, n, 0).unwrap();
        let block_size_max = max_block_size(&params, 131_072usize);

        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        let mut rep_dec = (1u32, 4u32, 8u32);
        let mut savings = 0isize;
        let mut mismatches = Vec::new();
        let mut block_index = 0usize;
        let mut base = 0usize;
        let mut raw_fallback_repcodes: Vec<(usize, usize, usize)> = Vec::new();
        while base < n {
            let rest = &data[base..];
            let block_size = optimal_block_size(rest, block_size_max, params.strategy, savings);
            let block_end = base + block_size;
            let (literals, sequences) = super::double_fast_sequences(
                &data,
                base,
                block_end,
                &params,
                &mut shared,
                block_size_max,
                0usize,
            )
            .unwrap();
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
            let repcode_count = sequences.iter().filter(|s| s.off_base < 4).count();
            let plain_count = sequences.len() - repcode_count;
            if compressed {
                let (sim_p0, sim_p1, sim_p2) =
                    simulate_decode_history(&sequences, rep_dec.0, rep_dec.1, rep_dec.2);
                let (shared_p0, shared_p1) = shared.rep_history();
                if shared_p0 != sim_p0 || shared_p1 != sim_p1 {
                    mismatches.push((block_index, shared_p0, shared_p1, sim_p0, sim_p1));
                }
                rep_dec = (sim_p0, sim_p1, sim_p2);
            } else {
                // Raw fallback: the decoder never decodes this block, so the
                // decode-simulated history is unchanged — while the matcher still
                // advanced the shared history with this block's sequences (a
                // REPCODE1 emission included).
                let (shared_p0, shared_p1) = shared.rep_history();
                if shared_p0 != rep_dec.0 || shared_p1 != rep_dec.1 {
                    mismatches.push((block_index, shared_p0, shared_p1, rep_dec.0, rep_dec.1));
                }
                if repcode_count > 0 {
                    raw_fallback_repcodes.push((block_index, repcode_count, plain_count));
                }
            }
            base = block_end;
            block_index += 1;
        }
        let detail = mismatches
            .iter()
            .map(|(i, s0, s1, d0, d1)| {
                format!("block {i}: raw shared=({s0},{s1}) vs decode-sim=({d0},{d1})")
            })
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
        let params = params_for_level_with_window(3, n, 0).unwrap();
        let block_size_max = max_block_size(&params, 131_072usize);

        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        let mut savings = 0isize;
        let mut block_index = 0usize;
        let mut base = 0usize;
        while base < n {
            let rest = &data[base..];
            let block_size = optimal_block_size(rest, block_size_max, params.strategy, savings);
            let block_end = base + block_size;
            let (literals, sequences) = super::double_fast_sequences(
                &data,
                base,
                block_end,
                &params,
                &mut shared,
                block_size_max,
                0usize,
            )
            .unwrap();
            let mut body = Vec::new();
            let compressed = encode_compressed_body(
                &data[base..block_end],
                &literals,
                sequences,
                &mut body,
                &EncodeBodyCtx {
                    params,
                    prev_huf: None,
                    prev_fse: &FseEntropy::default(),
                    max_block_size: block_size_max,
                },
            )
            .is_ok();
            assert_eq!(
                shared.offset_3, 8,
                "block {block_index} (compressed={compressed}): rep[2] must stay the inherited 8, got {}",
                shared.offset_3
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
}

#[cfg(test)]
mod tests_orig {
    use crate::compress::params::params_for_level_with_window;
    use crate::parameters::Strategy;

    #[test]
    fn seq_count_fixture_like() {
        let n = 131_072usize;
        let buf = crate::compress::parity_fixtures::fill_deterministic(n);
        let params = params_for_level_with_window(3, n, 17).unwrap();
        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        let (lit, seq) = super::double_fast_sequences(
            &buf,
            0,
            buf.len(),
            &params,
            &mut shared,
            131_072usize,
            0usize,
        )
        .unwrap();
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
