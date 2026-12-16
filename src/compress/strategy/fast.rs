//! Fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_fast_noDict_generic` (`zstd_fast.c`, `ZSTD_fast = 1`).
//!
//! The C fast path is a pipelined, stride-based match search that does NOT use
//! a chain table (chain size 0 for fast). It returns sequences carrying the raw
//! C `offBase` values (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::common::{count_match, read_le32};
use crate::error::Error;

use crate::compress::hash_table::hash_ptr;
use crate::compress::params::CParams;
use crate::compress::sequences::CompressSeq;

const HASH_READ_SIZE: usize = 8;
const K_STEP_INCR: usize = 1 << 7; // 1 << (kSearchStrength - 1); kSearchStrength = 8

fn hash_at(data: &[u8], index: usize, hlog: u32, mls: u32) -> u32 {
    hash_ptr(&data[index..], hlog, mls)
}

fn match_found(data: &[u8], current: usize, match_idx: usize, prefix_start: usize) -> bool {
    match_idx >= prefix_start && read_le32(data, current) == read_le32(data, match_idx)
}

/// Frame-persistent state for the Fast matcher (mirrors C `matchState`). The
/// hash table is created per job and kept across blocks so matches may point
/// back into the prefix or into previous blocks of the job.
pub(crate) struct FastState {
    table: Vec<u32>,
    rep_offset1: u32,
    rep_offset2: u32,
    initialized: bool,
    seeded: bool,
}

impl FastState {
    pub(crate) fn new(hash_log: u32) -> Self {
        Self {
            table: vec![0u32; 1usize << hash_log],
            rep_offset1: 0,
            rep_offset2: 0,
            initialized: false,
            seeded: false,
        }
    }

    fn table_set(&mut self, hash: u32, pos: u32) {
        self.table[hash as usize] = pos;
    }
}

/// Runs the fast matchfinder over `frame[block_start..block_end]` (absolute
/// indices, `frame` may carry a prefix that serves as history). With
/// `prefix_len > 0` the prefix positions are seeded into the hash table as
/// history (mirroring `ZSTD_fillHashTableForCCtx`) and the C repcodes are
/// invalidated (`rep=[0,0]`). Literal content is returned as the byte slice
/// `frame[anchor..block_end]` (relative content; absolute positions are used
/// internally for offsets).
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C fast loop structure; splitting would obscure the branch shape"
)]
pub(crate) fn fast_sequences(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    prefix_len: usize,
    params: &CParams,
    state: &mut FastState,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let data = frame;

    let hlog = params.hash_log;
    let mls = params.min_match;
    let window_size = 1usize << params.window_log;

    // Job-level initialization (once per job — the C match state is persisted
    // across blocks of a job). Non-first MT jobs (prefix loaded) go through
    // the C reference worker path: rep=[0,0] (ZSTD_invalidateRepCodes),
    // forceMaxWindow=true (loadedDictEnd=0, no ext-dict semantics),
    // deterministicRefPrefix=0 (prefix treated as raw content). Only the
    // no-prefix case seeds repcode starts (repStartValue).
    if !state.initialized {
        if prefix_len == 0 {
            state.rep_offset1 = 1; // repStartValue[0]
            state.rep_offset2 = 4; // repStartValue[1]
        } else {
            // Seed the hash table with prefix positions (C fill loop,
            // `ip + 3 < iend + 2`, dtlm=fast → extras skipped). Prefix-end is
            // `prefix_len - HASH_READ_SIZE` as `end - HASH_READ_SIZE`.
            let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
            let mut ip = 0usize;
            while ip + 3 < fi_end + 2 {
                let h = hash_at(data, ip, hlog, mls);
                state.table_set(h, u32::try_from(ip).map_err(|_| Error::InvalidBlock)?);
                ip += 3;
            }
            state.seeded = true;
        }
        state.initialized = true;
    }

    let iend = block_end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);
    // forceMaxWindow=true (non-first jobs): loadedDictEnd == 0, so the lowest
    // valid match index is the within-window floor (not an ext-dict limit).
    let prefix_start = iend.saturating_sub(window_size);

    let step_size = params.target_length as usize + usize::from(params.target_length == 0) + 1;

    let mut rep_offset1 = state.rep_offset1;
    let mut rep_offset2 = state.rep_offset2;
    let mut offset_saved1 = 0u32;
    let mut offset_saved2 = 0u32;

    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut anchor = block_start;

    let mut ip0 = block_start;
    if ip0 == prefix_start {
        ip0 += 1;
    }
    {
        let curr = ip0;
        // Same within-window limit as prefix_start (forceMaxWindow semantics).
        let window_low = curr.saturating_sub(window_size);
        let max_rep = curr.saturating_sub(window_low);
        if rep_offset2 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            offset_saved2 = rep_offset2;
            rep_offset2 = 0;
        }
        if rep_offset1 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            offset_saved1 = rep_offset1;
            rep_offset1 = 0;
        }
    }

    'restart: loop {
        let mut step = step_size;
        let mut next_step = ip0 + K_STEP_INCR;

        let mut ip1 = ip0 + 1;
        let mut ip2 = ip0 + step;
        let mut ip3 = ip2 + 1;
        if ip3 >= ilimit {
            break 'restart;
        }

        let mut hash0 = hash_at(data, ip0, hlog, mls);
        let mut hash1 = hash_at(data, ip1, hlog, mls);

        let mut match_idx = state.table[hash0 as usize] as usize;

        // `current0` tracks the ip0 of the current do-while iteration;
        // the C `_match` arm uses it to fill the current+2 position.
        let mut current0 = ip0;

        loop {
            // Load the repcode match for ip2 (unconditional in C). With
            // rep_offset1 == 0 it reads ip2 itself; the repcode check below
            // is gated on rep_offset1 > 0 anyway.
            let rval = if rep_offset1 > 0 {
                read_le32(data, ip2 - rep_offset1 as usize)
            } else {
                0
            };

            // Write back hash table entry.
            state.table_set(hash0, u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?);

            // Check repcode at ip2.
            if rep_offset1 > 0 && ip2 >= rep_offset1 as usize && read_le32(data, ip2) == rval {
                let ip0_start = ip2;
                let match0_start = ip0_start - rep_offset1 as usize;
                let backward =
                    usize::from(match0_start >= 1 && data[ip0_start - 1] == data[match0_start - 1]);
                let ip0_e = ip0_start - backward;
                let total = backward + 4 + count_match(data, ip0_start + 4, match0_start + 4, iend);
                let lit_len = ip0_e - anchor;
                literals.extend_from_slice(&data[anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: 1, // REPCODE1_TO_OFFBASE
                    match_length: total_u32,
                });
                // Write next hash table entry (it's already calculated).
                state.table_set(hash1, u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?);
                let anchor_next =
                    ip0_start + 4 + count_match(data, ip0_start + 4, match0_start + 4, iend);
                anchor = anchor_next;
                if anchor <= ilimit {
                    fill_positions(state, data, hlog, mls, current0, anchor)?;
                    drain_repcodes(
                        state,
                        data,
                        hlog,
                        mls,
                        ilimit,
                        iend,
                        &mut sequences,
                        &mut rep_offset1,
                        &mut rep_offset2,
                        &mut anchor,
                    )?;
                }
                ip0 = anchor;
                continue 'restart;
            }

            // First matchFound branch: check ip0 with the initial matchIdx.
            if match_found(data, ip0, match_idx, prefix_start) {
                // Write next hash table entry (it's already calculated).
                state.table_set(hash1, u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?);
                let raw_offset = u32::try_from(ip0.saturating_sub(match_idx))
                    .map_err(|_| Error::InvalidBlock)?;
                rep_offset2 = rep_offset1;
                rep_offset1 = raw_offset;
                // Backward extension.
                let mut ip0_e = ip0;
                let mut match0_e = match_idx;
                while ip0_e > anchor
                    && match0_e > prefix_start
                    && data[ip0_e - 1] == data[match0_e - 1]
                {
                    ip0_e -= 1;
                    match0_e -= 1;
                }
                let backward = ip0 - ip0_e;
                let total = backward + 4 + count_match(data, ip0 + 4, match_idx + 4, iend);
                let lit_len = ip0_e - anchor;
                literals.extend_from_slice(&data[anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: raw_offset.saturating_add(3), // OFFSET_TO_OFFBASE
                    match_length: total_u32,
                });
                let anchor_next = ip0_e + total;
                anchor = anchor_next;
                if anchor <= ilimit {
                    fill_positions(state, data, hlog, mls, current0, anchor)?;
                    drain_repcodes(
                        state,
                        data,
                        hlog,
                        mls,
                        ilimit,
                        iend,
                        &mut sequences,
                        &mut rep_offset1,
                        &mut rep_offset2,
                        &mut anchor,
                    )?;
                }
                ip0 = anchor;
                continue 'restart;
            }

            // Lookup ip1: hash ip2, advance positions, write back entry.
            match_idx = state.table[hash1 as usize] as usize;

            hash0 = hash1;
            hash1 = hash_at(data, ip2, hlog, mls);

            ip0 = ip1;
            ip1 = ip2;
            ip2 = ip3;

            // Write back hash table entry.
            current0 = ip0;
            state.table_set(hash0, u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?);

            // Second matchFound branch: check ip0 with the post-advance matchIdx.
            if match_found(data, ip0, match_idx, prefix_start) {
                // Write next hash table entry, since it's already calculated.
                if step <= 4 {
                    state.table_set(hash1, u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?);
                }
                let raw_offset = u32::try_from(ip0.saturating_sub(match_idx))
                    .map_err(|_| Error::InvalidBlock)?;
                rep_offset2 = rep_offset1;
                rep_offset1 = raw_offset;
                let mut ip0_e = ip0;
                let mut match0_e = match_idx;
                while ip0_e > anchor
                    && match0_e > prefix_start
                    && data[ip0_e - 1] == data[match0_e - 1]
                {
                    ip0_e -= 1;
                    match0_e -= 1;
                }
                let backward = ip0 - ip0_e;
                let total = backward + 4 + count_match(data, ip0 + 4, match_idx + 4, iend);
                let lit_len = ip0_e - anchor;
                literals.extend_from_slice(&data[anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: raw_offset.saturating_add(3), // OFFSET_TO_OFFBASE
                    match_length: total_u32,
                });
                let anchor_next = ip0_e + total;
                anchor = anchor_next;
                if anchor <= ilimit {
                    fill_positions(state, data, hlog, mls, current0, anchor)?;
                    drain_repcodes(
                        state,
                        data,
                        hlog,
                        mls,
                        ilimit,
                        iend,
                        &mut sequences,
                        &mut rep_offset1,
                        &mut rep_offset2,
                        &mut anchor,
                    )?;
                }
                ip0 = anchor;
                continue 'restart;
            }

            // Lookup ip1 again.
            match_idx = state.table[hash1 as usize] as usize;

            hash0 = hash1;
            hash1 = hash_at(data, ip2, hlog, mls);

            ip0 = ip1;
            ip1 = ip2;
            ip2 = ip0 + step;
            ip3 = ip1 + step;

            // Calculate step.
            if ip2 >= next_step {
                step += 1;
                next_step += K_STEP_INCR;
            }

            if ip3 >= ilimit {
                break;
            }
        }
        break 'restart;
    }

    if anchor < iend {
        literals.extend_from_slice(&data[anchor..iend]);
    }

    // C `_cleanup`: restore possibly-invalid repcodes and save for next block.
    offset_saved2 = if offset_saved1 != 0 && rep_offset1 != 0 {
        offset_saved1
    } else {
        offset_saved2
    };
    state.rep_offset1 = if rep_offset1 != 0 {
        rep_offset1
    } else {
        offset_saved1
    };
    state.rep_offset2 = if rep_offset2 != 0 {
        rep_offset2
    } else {
        offset_saved2
    };

    Ok((literals, sequences))
}

/// Fills the table at `current0 + 2` and at `ip0 - 2` (faithful to the C
/// `_match` arm).
fn fill_positions(
    state: &mut FastState,
    data: &[u8],
    hlog: u32,
    mls: u32,
    current0: usize,
    ip0: usize,
) -> Result<(), Error> {
    let fill_pos = current0 + 2;
    state.table_set(
        hash_at(data, fill_pos, hlog, mls),
        u32::try_from(fill_pos).map_err(|_| Error::InvalidBlock)?,
    );
    if ip0 >= 2 {
        state.table_set(
            hash_at(data, ip0 - 2, hlog, mls),
            u32::try_from(ip0 - 2).map_err(|_| Error::InvalidBlock)?,
        );
    }
    Ok(())
}

/// Immediate repcode drain (faithful to the C `_match` arm). Advances
/// `anchor` to the end of the last drained sequence.
#[expect(
    clippy::too_many_arguments,
    reason = "direct mirror of C repcode drain"
)]
fn drain_repcodes(
    state: &mut FastState,
    data: &[u8],
    hlog: u32,
    mls: u32,
    ilimit: usize,
    iend: usize,
    sequences: &mut Vec<CompressSeq>,
    rep_offset1: &mut u32,
    rep_offset2: &mut u32,
    anchor: &mut usize,
) -> Result<(), Error> {
    if *rep_offset2 == 0 {
        return Ok(());
    }
    let mut ip0 = *anchor;
    while ip0 <= ilimit
        && read_le32(data, ip0) == read_le32(data, ip0.saturating_sub(*rep_offset2 as usize))
    {
        let r_length = count_match(data, ip0 + 4, ip0 + 4 - *rep_offset2 as usize, iend) + 4;
        std::mem::swap(rep_offset2, rep_offset1);
        state.table_set(
            hash_at(data, ip0, hlog, mls),
            u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?,
        );
        ip0 += r_length;
        sequences.push(CompressSeq {
            literals_length: 0,
            off_base: 1, // REPCODE1_TO_OFFBASE
            match_length: u32::try_from(r_length).map_err(|_| Error::InvalidBlock)?,
        });
        *anchor = ip0;
    }
    Ok(())
}
