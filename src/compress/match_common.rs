//! Shared helpers for the noDict column-based matchfinders
//! (greedy / lazy / lazy2 / btlazy2): the initial repcode fixup, the repcode
//! first-match probe, the sequence store, and the immediate repcode drain.

use super::sequences::CompressSeq;
use crate::common::{REP_START, count_match, read_ne32};

/// Sentinel used when no search candidate improved the current match (mirrors the missing-candidate case in the C reference).
pub(crate) const OFFSET_BASE_CANDIDATE: u32 = 999_999_999;
use crate::error::Error;

/// Initial noDict repcode fixup before the match loop (ip starts at 1).
/// Zeros `offset_1`/`offset_2` when they exceed `max_rep = curr - window_low`.
/// Returns the (possibly zeroed) `(offset_1, offset_2)`.
pub(crate) const fn initial_repcode_fixup(window_size: usize, ip: usize) -> [u32; 2] {
    let mut offset = [REP_START[0], REP_START[1]];
    let curr = ip; // base is istart; positions are relative
    let window_low = curr.saturating_sub(window_size);
    let max_rep = curr - window_low;
    if offset[1] as usize > max_rep {
        offset[1] = 0;
    }
    if offset[0] as usize > max_rep {
        offset[0] = 0;
    }
    offset
}

/// Repcode check at `ip + 1` (depth != 0: does NOT store immediately).
pub(crate) fn repcode_first_match(data: &[u8], ip: usize, offset_1: u32, iend: usize) -> usize {
    if offset_1 == 0 || ip + 1 < offset_1 as usize {
        return 0;
    }
    if read_ne32(data, ip + 1 - offset_1 as usize) == read_ne32(data, ip + 1) {
        count_match(data, ip + 1 + 4, ip + 1 + 4 - offset_1 as usize, iend) + 4
    } else {
        0
    }
}

/// Appends the literal run and pushes a plain sequence; returns the new `ip`
/// (`start + match_length`).
pub(crate) fn emit_sequence(
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
    data: &[u8],
    anchor: usize,
    start: usize,
    offbase: u32,
    match_length: usize,
) -> Result<usize, Error> {
    let lit_length = start - anchor;
    literals.extend_from_slice(&data[anchor..start]);
    sequences.push(CompressSeq {
        literals_length: u32::try_from(lit_length).map_err(|_| Error::InvalidBlock)?,
        off_base: offbase,
        match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
    });
    Ok(start + match_length)
}

/// Immediate repcode drain (noDict): pushes repcode sequences while the rep
/// pattern is still present. Takes `ip` by reference (mutated through the
/// loop) and returns the final `ip`. The caller sets `anchor = ip`.
pub(crate) fn drain_repcodes(
    data: &[u8],
    ilimit: usize,
    iend: usize,
    ip: usize,
    offset: &mut [u32; 2],
    sequences: &mut Vec<CompressSeq>,
) -> Result<usize, Error> {
    let mut ip = ip;
    while ip <= ilimit
        && offset[1] > 0
        && read_ne32(data, ip) == read_ne32(data, ip.saturating_sub(offset[1] as usize))
    {
        let drain_length = count_match(data, ip + 4, ip + 4 - offset[1] as usize, iend) + 4;
        offset.swap(1, 0);
        sequences.push(CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: u32::try_from(drain_length).map_err(|_| Error::InvalidBlock)?,
        });
        ip += drain_length;
    }
    Ok(ip)
}

/// Repcode search at `ip` inside the lazy loops (depth >= 1); returns the
/// matched length or 0.
pub(crate) fn repcode_match_at(data: &[u8], ip: usize, offset_1: u32, iend: usize) -> usize {
    if offset_1 == 0 {
        return 0;
    }
    if read_ne32(data, ip) == read_ne32(data, ip.saturating_sub(offset_1 as usize)) {
        count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4
    } else {
        0
    }
}
