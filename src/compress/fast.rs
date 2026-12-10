//! Fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_fast_noDict_generic` (`zstd_fast.c`, `ZSTD_fast = 1`).
//!
//! The C fast path is a pipelined, stride-based match search that does NOT use
//! a chain table (chain size 0 for fast). It returns sequences carrying the raw
//! C `offBase` values (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::error::Error;

use super::hash_table::hash_ptr;
use super::params::CParams;
use super::sequences::CompressSeq;

const HASH_READ_SIZE: usize = 8;
const K_STEP_INCR: usize = 1 << 7; // 1 << (kSearchStrength - 1); kSearchStrength = 8

fn read_le32(data: &[u8], idx: usize) -> u32 {
    let bytes = data.get(idx..idx + 4).unwrap_or(&[0, 0, 0, 0]);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Number of bytes of match at `ins` starting at `match_pos`, capped at `iend`.
/// Equivalent to the C `ZSTD_count` (byte loops; same accounting).
const fn count_match(data: &[u8], ins: usize, match_pos: usize, iend: usize) -> usize {
    let mut n = 0usize;
    while ins + n < iend && match_pos + n < data.len() && data[ins + n] == data[match_pos + n] {
        n += 1;
    }
    n
}

fn hash_at(data: &[u8], index: usize, hlog: u32, mls: u32) -> u32 {
    hash_ptr(&data[index..], hlog, mls)
}

fn match_found(data: &[u8], current: usize, match_idx: usize, prefix_start: usize) -> bool {
    match_idx >= prefix_start && read_le32(data, current) == read_le32(data, match_idx)
}

struct FastState<'a> {
    data: &'a [u8],
    table: Vec<u32>,
    anchor: usize,
    rep_offset1: u32,
    rep_offset2: u32,
}

impl FastState<'_> {
    fn table_set(&mut self, hash: u32, pos: u32) {
        self.table[hash as usize] = pos;
    }

    /// Fills the table at `current0 + 2` and at `ip0 - 2` (faithful to the C
    /// `_match` arm).
    fn fill_positions(
        &mut self,
        hlog: u32,
        mls: u32,
        iend: usize,
        current0: usize,
        ip0: usize,
    ) -> Result<(), Error> {
        let fill_pos = current0 + 2;
        if fill_pos < iend {
            self.table_set(
                hash_at(self.data, fill_pos, hlog, mls),
                u32::try_from(fill_pos).map_err(|_| Error::InvalidBlock)?,
            );
        }
        if ip0 >= 2 {
            self.table_set(
                hash_at(self.data, ip0 - 2, hlog, mls),
                u32::try_from(ip0 - 2).map_err(|_| Error::InvalidBlock)?,
            );
        }
        Ok(())
    }

    /// Immediate repcode drain (faithful to the C `_match` arm). Advances
    /// `anchor` to the end of the last drained sequence.
    fn drain_repcodes(
        &mut self,
        hlog: u32,
        mls: u32,
        ilimit: usize,
        iend: usize,
        sequences: &mut Vec<CompressSeq>,
    ) -> Result<(), Error> {
        if self.rep_offset2 == 0 {
            return Ok(());
        }
        let mut ip0 = self.anchor;
        while ip0 <= ilimit
            && read_le32(self.data, ip0)
                == read_le32(self.data, ip0.saturating_sub(self.rep_offset2 as usize))
        {
            let r_length = count_match(
                self.data,
                ip0 + 4,
                ip0 + 4 - self.rep_offset2 as usize,
                iend,
            ) + 4;
            std::mem::swap(&mut self.rep_offset2, &mut self.rep_offset1);
            self.table_set(
                hash_at(self.data, ip0, hlog, mls),
                u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?,
            );
            ip0 += r_length;
            sequences.push(CompressSeq {
                literals_length: 0,
                off_base: 1, // REPCODE1_TO_OFFBASE
                match_length: u32::try_from(r_length).map_err(|_| Error::InvalidBlock)?,
            });
            self.anchor = ip0;
        }
        Ok(())
    }
}

/// Runs the fast matchfinder on one block and returns `(literals, sequences)`.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C fast loop structure; splitting would obscure the branch shape"
)]
pub(crate) fn fast_sequences(
    data: &[u8],
    params: &CParams,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let src_size = data.len();
    if src_size <= HASH_READ_SIZE {
        return Ok((data.to_vec(), Vec::new()));
    }

    let hlog = params.hash_log;
    let mls = params.min_match;
    let window_size = 1usize << params.window_log;

    let iend = src_size;
    let ilimit = iend - HASH_READ_SIZE;
    let prefix_start = iend.saturating_sub(window_size);

    let step_size = params.target_length as usize + usize::from(params.target_length == 0) + 1;

    // The C fast path does NOT pre-fill the hash table for a regular block;
    // the table is filled incrementally inside the match arm (current0+2
    // and ip0-2). Start empty.
    let mut state = FastState {
        data,
        table: vec![0u32; 1usize << hlog],
        anchor: 0,
        rep_offset1: 1, // repStartValue[0]
        rep_offset2: 4, // repStartValue[1]
    };
    let mut literals = Vec::new();
    let mut sequences = Vec::new();

    let mut ip0 = 0usize;
    if ip0 == prefix_start {
        ip0 += 1;
    }
    {
        let curr = ip0;
        let window_low = curr.saturating_sub(window_size);
        let max_rep = curr.saturating_sub(window_low);
        // repStartValue rep offsets are out of the prefix; invalidate them
        // (the C saves them in offsetSaved1/2 which are only needed for the
        // cross-block rep history, which we do not propagate).
        if state.rep_offset2 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            state.rep_offset2 = 0;
        }
        if state.rep_offset1 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            state.rep_offset1 = 0;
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
            let rval = if state.rep_offset1 > 0 {
                read_le32(data, ip2 - state.rep_offset1 as usize)
            } else {
                0
            };

            // Write back hash table entry.
            state.table_set(hash0, u32::try_from(ip0).map_err(|_| Error::InvalidBlock)?);

            // Check repcode at ip2.
            if state.rep_offset1 > 0
                && ip2 >= state.rep_offset1 as usize
                && read_le32(data, ip2) == rval
            {
                let ip0_start = ip2;
                let match0_start = ip0_start - state.rep_offset1 as usize;
                let backward =
                    usize::from(match0_start >= 1 && data[ip0_start - 1] == data[match0_start - 1]);
                let ip0_e = ip0_start - backward;
                let total = backward + 4 + count_match(data, ip0_start + 4, match0_start + 4, iend);
                let lit_len = ip0_e - state.anchor;
                literals.extend_from_slice(&data[state.anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: 1, // REPCODE1_TO_OFFBASE
                    match_length: total_u32,
                });
                // Write next hash table entry (it's already calculated).
                state.table_set(hash1, u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?);
                let anchor =
                    ip0_start + 4 + count_match(data, ip0_start + 4, match0_start + 4, iend);
                state.anchor = anchor;
                if anchor <= ilimit {
                    state.fill_positions(hlog, mls, iend, current0, anchor)?;
                    state.drain_repcodes(hlog, mls, ilimit, iend, &mut sequences)?;
                }
                ip0 = state.anchor;
                continue 'restart;
            }

            // First matchFound branch: check ip0 with the initial matchIdx.
            if match_found(data, ip0, match_idx, prefix_start) {
                // Write next hash table entry (it's already calculated).
                state.table_set(hash1, u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?);
                let raw_offset = u32::try_from(ip0.saturating_sub(match_idx))
                    .map_err(|_| Error::InvalidBlock)?;
                state.rep_offset2 = state.rep_offset1;
                state.rep_offset1 = raw_offset;
                // Backward extension.
                let mut ip0_e = ip0;
                let mut match0_e = match_idx;
                while ip0_e > state.anchor
                    && match0_e > prefix_start
                    && data[ip0_e - 1] == data[match0_e - 1]
                {
                    ip0_e -= 1;
                    match0_e -= 1;
                }
                let backward = ip0 - ip0_e;
                let total = backward + 4 + count_match(data, ip0 + 4, match_idx + 4, iend);
                let lit_len = ip0_e - state.anchor;
                literals.extend_from_slice(&data[state.anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: raw_offset.saturating_add(3), // OFFSET_TO_OFFBASE
                    match_length: total_u32,
                });
                // _match
                let anchor = ip0_e + total;
                state.anchor = anchor;
                if anchor <= ilimit {
                    state.fill_positions(hlog, mls, iend, current0, anchor)?;
                    state.drain_repcodes(hlog, mls, ilimit, iend, &mut sequences)?;
                }
                ip0 = state.anchor;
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
                state.rep_offset2 = state.rep_offset1;
                state.rep_offset1 = raw_offset;
                let mut ip0_e = ip0;
                let mut match0_e = match_idx;
                while ip0_e > state.anchor
                    && match0_e > prefix_start
                    && data[ip0_e - 1] == data[match0_e - 1]
                {
                    ip0_e -= 1;
                    match0_e -= 1;
                }
                let backward = ip0 - ip0_e;
                let total = backward + 4 + count_match(data, ip0 + 4, match_idx + 4, iend);
                let lit_len = ip0_e - state.anchor;
                literals.extend_from_slice(&data[state.anchor..ip0_e]);
                let total_u32 = u32::try_from(total).map_err(|_| Error::InvalidBlock)?;
                let lit_len_u32 = u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?;
                sequences.push(CompressSeq {
                    literals_length: lit_len_u32,
                    off_base: raw_offset.saturating_add(3), // OFFSET_TO_OFFBASE
                    match_length: total_u32,
                });
                let anchor = ip0_e + total;
                state.anchor = anchor;
                if anchor <= ilimit {
                    state.fill_positions(hlog, mls, iend, current0, anchor)?;
                    state.drain_repcodes(hlog, mls, ilimit, iend, &mut sequences)?;
                }
                ip0 = state.anchor;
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

    if state.anchor < iend {
        literals.extend_from_slice(&data[state.anchor..iend]);
    }
    Ok((literals, sequences))
}
