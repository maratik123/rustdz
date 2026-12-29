//! Fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_fast_noDict_generic` (`zstd_fast.c`, `ZSTD_fast = 1`).
//!
//! The C fast path is a pipelined, stride-based match search that does NOT use
//! a chain table (chain size 0 for fast). It returns sequences carrying the raw
//! C `offBase` values (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::common::{REP_START, REP_START_LEN, count_match, read_ne32};
use crate::compress::consts::HASH_READ_SIZE;
use crate::compress::hash_table::{ensure_table_size, hash_ptr};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::double_fast::clamp_rep_offsets;
use crate::error::Error;

const K_STEP_INCR: usize = 1 << 7; // 1 << (kSearchStrength - 1); kSearchStrength = 8

fn match_found(
    data: &[u8],
    current: usize,
    match_idx: usize,
    prefix_start: usize,
    dict_valid: bool,
) -> bool {
    (dict_valid || match_idx >= prefix_start)
        && read_ne32(data, current) == read_ne32(data, match_idx)
}

/// Frame-persistent state for the Fast matcher (mirrors C `matchState`). The
/// hash table is owned by the frame-level scratch and kept across blocks so
/// matches may point back into the prefix or into previous blocks of the job.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FastState {
    pub(crate) rep_offset: [u32; 2],
    pub(crate) initialized: bool,
    seeded: bool,
}

/// Shared segment inputs for a fast-matchfinder pass (frame range + per-job
/// persistent state), grouping the per-segment threading arguments.
pub(crate) struct FastSegmentInput<'a> {
    pub frame: &'a [u8],
    pub block_start: usize,
    pub block_end: usize,
    pub prefix_len: usize,
    pub params: &'a CParams,
    pub table: &'a mut Vec<u32>,
    pub state: &'a mut FastState,
    /// Prefix is a real dictionary (first job), not a contiguous MT overlap
    /// prefix: C keeps the dictionary valid while `iend - window <= prefix_len`,
    /// using the extDict bounds instead of the noDict `iend - window` bound.
    pub dict_prefix: bool,
    /// Buffered `inBuff` wrap: non-contiguous segment, rep clamp low bound
    /// is `block_start` (C `dictLimit` jump).
    pub input_wrap: bool,
}

/// Runs the fast matchfinder over `frame[block_start..block_end]` (absolute
/// indices, `frame` may carry a prefix that serves as history). With
/// `prefix_len > 0` the prefix positions are seeded into the hash table as
/// history (mirroring `ZSTD_fillHashTableForCCtx`) and the C repcodes are
/// invalidated (`rep=[0,0]`). Literal content is returned as the byte slice
/// `frame[anchor..block_end]` (relative content; absolute positions are used
/// internally for offsets).
/// Shared mutable state for a fast-matchfinder pass over a block
/// (mirrors the C `_state` locals: literals, sequences, anchor, repcodes).
struct FastBlock<'a> {
    data: &'a [u8],
    state: &'a mut FastState,
    table: &'a mut Vec<u32>,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
    anchor: usize,
    rep_offset: [u32; 2],
    prefix_start: usize,
    prefix_len: usize,
    dict_valid: bool,
    ilimit: usize,
    iend: usize,
    hlog: u8,
    mls: MinMatch,
}

impl FastBlock<'_> {
    /// Mirrors the C `_match` arm: emits the literal run, the match sequence
    /// (backward-extended), and re-fills/drains repcodes.
    fn emit_plain_match(
        &mut self,
        hash1: u32,
        ip1: usize,
        ip0: usize,
        match_idx: usize,
        write_hash1: bool,
        current0: usize,
    ) -> Result<(), Error> {
        if write_hash1 {
            self.table[hash1 as usize] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
        }
        let raw_offset =
            u32::try_from(ip0.saturating_sub(match_idx)).map_err(|_| Error::InvalidBlock)?;
        self.rep_offset[1] = self.rep_offset[0];
        self.rep_offset[0] = raw_offset;
        let mut ip0_e = ip0;
        let mut match0_e = match_idx;
        let bound = if self.dict_valid {
            if match_idx < self.prefix_len {
                0
            } else {
                self.prefix_len
            }
        } else {
            self.prefix_start
        };
        while ip0_e > self.anchor
            && match0_e > bound
            && self.data[ip0_e - 1] == self.data[match0_e - 1]
        {
            ip0_e -= 1;
            match0_e -= 1;
        }
        let backward = ip0 - ip0_e;
        let total = backward + 4 + count_match(self.data, ip0 + 4, match_idx + 4, self.iend);
        let lit_len = ip0_e - self.anchor;
        self.literals
            .extend_from_slice(&self.data[self.anchor..ip0_e]);
        let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
        let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
        self.sequences.push(CompressSeq {
            literals_length: lit_len_u32,
            off_base: raw_offset.saturating_add(REP_START_LEN), // OFFSET_TO_OFFBASE
            match_length: total_u32,
        });
        self.anchor = ip0_e + total;
        if self.anchor <= self.ilimit {
            fill_positions(
                self.table,
                self.data,
                self.hlog,
                self.mls,
                current0,
                self.anchor,
            )?;
            self.drain_repcodes()?;
        }
        Ok(())
    }

    /// Mirrors the C repcode arm: repcode match at `ip2`.
    fn emit_repcode_match(
        &mut self,
        hash1: u32,
        ip1: usize,
        ip2: usize,
        rep_offset1_match: u32,
        current0: usize,
    ) -> Result<(), Error> {
        let ip0_start = ip2;
        let match0_start = ip0_start - rep_offset1_match as usize;
        let backward = usize::from(
            match0_start >= 1 && self.data[ip0_start - 1] == self.data[match0_start - 1],
        );
        let ip0_e = ip0_start - backward;
        let total =
            backward + 4 + count_match(self.data, ip0_start + 4, match0_start + 4, self.iend);
        let lit_len = ip0_e - self.anchor;
        self.literals
            .extend_from_slice(&self.data[self.anchor..ip0_e]);
        let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
        let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
        self.sequences.push(CompressSeq {
            literals_length: lit_len_u32,
            off_base: 1, // REPCODE1_TO_OFFBASE
            match_length: total_u32,
        });
        self.table[hash1 as usize] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
        self.anchor =
            ip0_start + 4 + count_match(self.data, ip0_start + 4, match0_start + 4, self.iend);
        if self.anchor <= self.ilimit {
            fill_positions(
                self.table,
                self.data,
                self.hlog,
                self.mls,
                current0,
                self.anchor,
            )?;
            self.drain_repcodes()?;
        }
        Ok(())
    }

    /// The 'restart' loop over the block.
    fn run(&mut self, step_size: usize, ip0: &mut usize) -> Result<(), Error> {
        'restart: loop {
            let mut step = step_size;
            let mut next_step = *ip0 + K_STEP_INCR;

            let mut ip1 = *ip0 + 1;
            let mut ip2 = *ip0 + step;
            let mut ip3 = ip2 + 1;
            if ip3 >= self.ilimit {
                break 'restart;
            }

            let mut hash0 = hash_ptr(&self.data[*ip0..], self.hlog, self.mls);
            let mut hash1 = hash_ptr(&self.data[ip1..], self.hlog, self.mls);

            let mut match_idx = self.table[hash0 as usize] as usize;

            // `current0` tracks the ip0 of the current do-while iteration;
            // the C `_match` arm uses it to fill the current+2 position.
            let mut current0 = *ip0;

            loop {
                // Load the repcode match for ip2 (unconditional in C). With
                // rep_offset1 == 0 it reads ip2 itself; the repcode check below
                // is gated on rep_offset1 > 0 anyway.
                let rval = if self.rep_offset[0] > 0 {
                    read_ne32(self.data, ip2 - self.rep_offset[0] as usize)
                } else {
                    0
                };

                // Write back hash table entry.
                self.table[hash0 as usize] =
                    u32::try_from(*ip0).map_err(|_| Error::InvalidBlock)?;

                // Check repcode at ip2.
                if self.rep_offset[0] > 0
                    && ip2 >= self.rep_offset[0] as usize
                    && read_ne32(self.data, ip2) == rval
                {
                    let rep_offset1_match = self.rep_offset[0];
                    self.emit_repcode_match(hash1, ip1, ip2, rep_offset1_match, current0)?;
                    *ip0 = self.anchor;
                    continue 'restart;
                }

                // First matchFound branch: check ip0 with the initial matchIdx.
                if match_found(
                    self.data,
                    *ip0,
                    match_idx,
                    self.prefix_start,
                    self.dict_valid,
                ) {
                    self.emit_plain_match(hash1, ip1, *ip0, match_idx, true, current0)?;
                    *ip0 = self.anchor;
                    continue 'restart;
                }

                // Lookup ip1: hash ip2, advance positions, write back entry.
                match_idx = self.table[hash1 as usize] as usize;

                hash0 = hash1;
                hash1 = hash_ptr(&self.data[ip2..], self.hlog, self.mls);

                *ip0 = ip1;
                ip1 = ip2;
                ip2 = ip3;

                // Write back hash table entry.
                current0 = *ip0;
                self.table[hash0 as usize] =
                    u32::try_from(*ip0).map_err(|_| Error::InvalidBlock)?;

                // Second matchFound branch: check ip0 with the post-advance matchIdx.
                if match_found(
                    self.data,
                    *ip0,
                    match_idx,
                    self.prefix_start,
                    self.dict_valid,
                ) {
                    self.emit_plain_match(hash1, ip1, *ip0, match_idx, step <= 4, current0)?;
                    *ip0 = self.anchor;
                    continue 'restart;
                }

                // Lookup ip1 again.
                match_idx = self.table[hash1 as usize] as usize;

                hash0 = hash1;
                hash1 = hash_ptr(&self.data[ip2..], self.hlog, self.mls);

                *ip0 = ip1;
                ip1 = ip2;
                ip2 = *ip0 + step;
                ip3 = ip1 + step;

                // Calculate step.
                if ip2 >= next_step {
                    step += 1;
                    next_step += K_STEP_INCR;
                }

                if ip3 >= self.ilimit {
                    break;
                }
            }
            break 'restart;
        }
        Ok(())
    }

    /// Immediate repcode drain (faithful to the C `_match` arm). Advances
    /// `anchor` to the end of the last drained sequence.
    fn drain_repcodes(&mut self) -> Result<(), Error> {
        if self.rep_offset[1] == 0 {
            return Ok(());
        }
        let mut ip0 = self.anchor;
        while ip0 <= self.ilimit
            && read_ne32(self.data, ip0)
                == read_ne32(self.data, ip0.saturating_sub(self.rep_offset[1] as usize))
        {
            let r_length = count_match(
                self.data,
                ip0 + 4,
                ip0 + 4 - self.rep_offset[1] as usize,
                self.iend,
            ) + 4;
            self.rep_offset.swap(1, 0);
            self.table[hash_ptr(&self.data[ip0..], self.hlog, self.mls) as usize] =
                u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?;
            ip0 += r_length;
            self.sequences.push(CompressSeq {
                literals_length: 0,
                off_base: 1, // REPCODE1_TO_OFFBASE
                match_length: u32::try_from(r_length).map_err(|_| Error::InvalidBlock)?,
            });
            self.anchor = ip0;
        }
        Ok(())
    }
}

/// Job-level initialization (once per job — the C match state is persisted
/// across blocks of a job). Non-first MT jobs (prefix loaded) go through the
/// C reference worker path: rep=[0,0] (`ZSTD_invalidateRepCodes`),
/// forceMaxWindow=true (loadedDictEnd=0, no ext-dict semantics),
/// deterministicRefPrefix=0 (prefix treated as raw content). Only the
/// no-prefix case seeds repcode starts (repStartValue).
fn init_job_state(
    state: &mut FastState,
    table: &mut Vec<u32>,
    data: &[u8],
    hlog: u8,
    mls: MinMatch,
    prefix_len: usize,
) -> Result<(), Error> {
    ensure_table_size(table, hlog);
    if state.initialized {
        return Ok(());
    }
    if prefix_len == 0 {
        state.rep_offset = [REP_START[0], REP_START[1]];
    } else {
        // Seed the hash table with prefix positions (C fill loop,
        // `ip + 3 < iend + 2`, dtlm=fast → extras skipped). Prefix-end is
        // `prefix_len - HASH_READ_SIZE` as `end - HASH_READ_SIZE`.
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mut ip = 0usize;
        while ip + 3 < fi_end + 2 {
            let h = hash_ptr(&data[ip..], hlog, mls);
            table[h as usize] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            ip += 3;
        }
        state.seeded = true;
    }
    state.initialized = true;
    Ok(())
}

/// C `_cleanup`: restore possibly-invalid repcodes and save for next block.
const fn cleanup_job_state(offset_saved: [u32; 2], rep_offset: [u32; 2]) -> [u32; 2] {
    [
        if rep_offset[0] != 0 {
            rep_offset[0]
        } else {
            offset_saved[0]
        },
        if rep_offset[1] != 0 {
            rep_offset[1]
        } else if offset_saved[0] != 0 && rep_offset[0] != 0 {
            offset_saved[0]
        } else {
            offset_saved[1]
        },
    ]
}

/// Runs the fast matchfinder over `frame[block_start..block_end]` (absolute
/// indices, `frame` may carry a prefix that serves as history). With
/// `prefix_len > 0` the prefix positions are seeded into the hash table as
/// history (mirroring `ZSTD_fillHashTableForCCtx`) and the C repcodes are
/// invalidated (`rep=[0,0]`). Literal content is returned as the byte slice
/// `frame[anchor..block_end]` (relative content; absolute positions are used
/// internally for offsets).
pub(crate) fn fast_sequences(
    input: FastSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let FastSegmentInput {
        frame,
        block_start,
        block_end,
        prefix_len,
        params,
        table,
        state,
        dict_prefix,
        input_wrap,
    } = input;
    let data = frame;

    let hlog = params.hash_log.get();
    let mls = params.min_match;
    let window_size = 1usize << params.window_log.get();

    init_job_state(state, table, data, hlog, mls, prefix_len)?;

    let iend = block_end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);
    // forceMaxWindow=true (non-first jobs): loadedDictEnd == 0, so the lowest
    // valid match index is the within-window floor (not an ext-dict limit).
    let prefix_start = iend.saturating_sub(window_size);
    let dict_valid = prefix_len > 0 && dict_prefix && prefix_start <= prefix_len;

    let step_size = params.target_length as usize + usize::from(params.target_length == 0) + 1;

    let mut rep_offset = state.rep_offset;
    let mut offset_saved = [0u32, 0u32];

    let mut ip = if dict_valid {
        block_start
    } else {
        block_start + usize::from(block_start == prefix_start)
    };
    // As in DFast: dict-valid low bound 0; `inBuff` wrap low bound
    // `block_start`; otherwise the window floor (`ip - window_size`).
    let clamp_window = if dict_valid {
        ip
    } else if input_wrap {
        ip.saturating_sub(block_start)
    } else {
        window_size
    };
    clamp_rep_offsets(&mut rep_offset, &mut offset_saved, ip, clamp_window)?;

    let mut block = FastBlock {
        data,
        state,
        table,
        literals,
        sequences,
        anchor: block_start,
        rep_offset,
        prefix_start,
        prefix_len,
        dict_valid,
        ilimit,
        iend,
        hlog,
        mls,
    };
    block.run(step_size, &mut ip)?;

    if block.anchor < iend {
        block.literals.extend_from_slice(&data[block.anchor..iend]);
    }

    let rep = cleanup_job_state(offset_saved, block.rep_offset);
    block.state.rep_offset = rep;

    Ok(())
}

/// Fills the table at `current0 + 2` and at `ip0 - 2` (faithful to the C
/// `_match` arm).
fn fill_positions(
    table: &mut [u32],
    data: &[u8],
    hlog: u8,
    mls: MinMatch,
    current0: usize,
    ip0: usize,
) -> Result<(), Error> {
    let fill_pos = current0 + 2;
    table[hash_ptr(&data[fill_pos..], hlog, mls) as usize] =
        u32::try_from(fill_pos).map_err(|_| Error::InvalidBlock)?;
    if ip0 >= 2 {
        table[hash_ptr(&data[ip0 - 2..], hlog, mls) as usize] =
            u32::try_from(ip0 - 2).map_err(|_| Error::InvalidBlock)?;
    }
    Ok(())
}
