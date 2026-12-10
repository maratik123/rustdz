//! Greedy matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `depth=0`, `search_hashChain`,
//! `ZSTD_noDict`), i.e. the column-based chain-table matchfinder.
//!
//! The row-based matchfinder (`search_rowHash`) is not ported: for level-3
//! parameters (W17/W23, `windowLog > 14`) the C reference actually dispatches
//! through the row path, so byte-exact parity for level-3 output requires
//! the row path as well. This column port is used for plain greedy output and
//! pins the deterministic matchfinder behavior on a W17 block with the C
//! reference as the oracle; the level-3 parity fixtures remain expected to
//! fail at the entropy coding step (see docs/3.1.8-parity-port.md).
//!
//! Repcodes: `rep[0] = 1`, `rep[1] = 4` (repStartValue). Rep history is not
//! propagated across blocks (matches Fast/DoubleFast scaffold behavior).
//! Sequences carry raw C `offBase` values (1..3 for repcodes, `offset + 3`
//! for plain offsets).

use std::mem::size_of;

use crate::error::Error;

use super::hash_table::hash_ptr;
use super::params::CParams;
use super::sequences::CompressSeq;

pub(crate) const REP_NUM: u32 = 3;
/// Mirrors `repStartValue[3]` in the C reference.
pub(crate) const REP_START_1: u32 = 1;
pub(crate) const REP_START_2: u32 = 4;
pub(crate) const K_SEARCH_STRENGTH: usize = 8;
pub(crate) const K_LAZY_SKIPPING_STEP: usize = 8;
/// Mirrors `OFFSET_TO_OFFBASE`: plain offsets are stored as `offset + 3`.
pub(crate) const fn offset_to_offbase(offset: u32) -> u32 {
    offset + REP_NUM
}
pub(crate) const fn offbase_is_offset(offbase: u32) -> bool {
    offbase > REP_NUM
}
pub(crate) const fn offbase_to_offset(offbase: u32) -> u32 {
    offbase - REP_NUM
}

/// Little-endian reads; short/missing data reads as zero (mirrors the scaffold
/// in `hash_table.rs`).
pub(crate) fn read_le32(data: &[u8], index: usize) -> u32 {
    let bytes = data.get(index..index + 4).unwrap_or(&[0, 0, 0, 0]);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(crate) fn read_le16(data: &[u8], index: usize) -> u16 {
    let bytes = data.get(index..index + 2).unwrap_or(&[0, 0]);
    u16::from_le_bytes([bytes[0], bytes[1]])
}

pub(crate) fn read_le64(data: &[u8], index: usize) -> u64 {
    let bytes = data.get(index..index + 8).unwrap_or(&[0; 8]);
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    u64::from_le_bytes(arr)
}

/// Number of leading bytes common to the first 8 bytes at `match_pos`/`ins`.
/// Mirrors C `ZSTD_NbCommonBytes` on little-endian 64-bit reads:
/// `trailing_zeros64 >> 3`.
pub(crate) const fn nb_common_bytes(diff: u64) -> usize {
    (diff.trailing_zeros() >> 3) as usize
}

/// Mirrors C `ZSTD_count` (64-bit fast path, 32/16/byte tail). `p_in_limit` is
/// `iLimit` (or `iend` for the repcode paths).
pub(crate) fn count_match(data: &[u8], ins: usize, match_pos: usize, p_in_limit: usize) -> usize {
    let p_start = ins;
    let p_loop_limit = p_in_limit.saturating_sub(size_of::<usize>() - 1);
    let mut ins = ins;
    let mut mpos = match_pos;
    if ins < p_loop_limit {
        let diff = read_le64(data, mpos) ^ read_le64(data, ins);
        if diff != 0 {
            return nb_common_bytes(diff);
        }
        ins += 8;
        mpos += 8;
        while ins < p_loop_limit {
            let diff = read_le64(data, mpos) ^ read_le64(data, ins);
            if diff == 0 {
                ins += 8;
                mpos += 8;
                continue;
            }
            ins += nb_common_bytes(diff);
            return ins - p_start;
        }
    }
    if ins < p_in_limit.saturating_sub(3) && read_le32(data, mpos) == read_le32(data, ins) {
        ins += 4;
        mpos += 4;
    }
    if ins < p_in_limit.saturating_sub(1) && read_le16(data, mpos) == read_le16(data, ins) {
        ins += 2;
        mpos += 2;
    }
    if ins < p_in_limit && data.get(mpos) == data.get(ins) && data.get(mpos).is_some() {
        ins += 1;
    }
    ins - p_start
}

/// Column-based chain table matchfinder state, mirroring C `ZSTD_MatchState_t`
/// fields used by `search_hashChain`.
pub(crate) struct ColumnState<'a> {
    pub data: &'a [u8],
    pub hash_log: u32,
    pub chain_log: u32,
    pub hash_table: Vec<usize>,
    pub chain_table: Vec<usize>,
    pub next_to_update: usize,
    pub lazy_skipping: bool,
    pub window_log: u32,
    pub search_log: u32,
}

impl ColumnState<'_> {
    pub(crate) const fn chain_mask(&self) -> usize {
        (1usize << self.chain_log) - 1
    }

    pub(crate) const fn chain_size(&self) -> usize {
        1usize << self.chain_log
    }

    /// Mirrors C `ZSTD_insertAndFindFirstIndex_internal`: catch up positions
    /// `next_to_update..target-1` into the hash table, then return the hash
    /// table entry for `ip` (the position is never inserted itself). The
    /// lazy-skipping mode inserts at most one position.
    pub(crate) fn insert_and_find_first_index(&mut self, ip: usize, mls: u32) -> usize {
        let target = ip; // base is istart; positions are relative
        let mask = self.chain_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx..], self.hash_log, mls);
            self.chain_table[idx & mask] = self.hash_table[h as usize];
            self.hash_table[h as usize] = idx;
            idx += 1;
            if self.lazy_skipping {
                break;
            }
        }
        self.next_to_update = target;
        let h = hash_ptr(&self.data[ip..], self.hash_log, mls);
        self.hash_table[h as usize]
    }

    /// Mirrors C `ZSTD_HcFindBestMatch` (column path). Returns the match length
    /// and the offset as an offBase (or `u32::MAX` sentinel when nothing improved).
    pub(crate) fn hc_find_best_match(
        &mut self,
        ip: usize,
        i_limit: usize,
        ml_init: usize,
        mls: u32,
    ) -> (usize, u32) {
        let base = 0usize;
        let curr = ip - base;
        let max_distance = 1usize << self.window_log;
        let lowest_valid = 0usize; // noDict, no dictionary: within window only
        let within_max_distance = if curr - lowest_valid > max_distance {
            curr - max_distance
        } else {
            lowest_valid
        };
        let low_limit = within_max_distance;
        let chain_size = self.chain_size();
        let min_chain = curr.saturating_sub(chain_size);
        let mut nb_attempts = 1usize << self.search_log;
        let mut ml = ml_init;
        let mut offbase_found = u32::MAX;

        let mut match_index = self.insert_and_find_first_index(curr, mls);

        while match_index >= low_limit && nb_attempts > 0 {
            let mut current_ml = 0usize;
            // Column path: match = base + match_index, no dict.
            let match_pos = base + match_index;
            if read_le32(self.data, match_pos + ml - 3) == read_le32(self.data, ip + ml - 3) {
                current_ml = count_match(self.data, ip, match_pos, i_limit);
            }
            if current_ml > ml {
                ml = current_ml;
                offbase_found =
                    offset_to_offbase(u32::try_from(curr - match_index).unwrap_or(u32::MAX));
                if ip + current_ml == i_limit {
                    break; // best possible, avoids read overflow
                }
            }
            if match_index <= min_chain {
                break;
            }
            match_index = self.chain_table[match_index & self.chain_mask()];
            nb_attempts -= 1;
        }
        (ml, offbase_found)
    }
}

/// Greedy matchfinder: ported `ZSTD_compressBlock_greedy`.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the Fast/DoubleFast scaffold contract.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C reference structure one-to-one"
)]
pub(crate) fn greedy_sequences(
    data: &[u8],
    params: &CParams,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let total = data.len();
    let mls = params.min_match.clamp(4, 6);
    let window_size = 1usize << params.window_log;
    let iend = total;
    let ilimit = iend.saturating_sub(8);
    let anchor_start = 0usize;
    let mut anchor = anchor_start;
    let mut offset_1 = REP_START_1;
    let mut offset_2 = REP_START_2;
    let mut offset_saved1 = 0u32;
    let mut offset_saved2 = 0u32;

    // Initial noDict fixup (before the match loop). The ip starts at 1.
    let mut ip = 1usize; // ip += (dictAndPrefixLength == 0)
    {
        let curr = ip; // base is istart; positions are relative
        let window_low = curr.saturating_sub(window_size);
        let max_rep = curr - window_low;
        if offset_2 as usize > max_rep {
            offset_saved2 = offset_2;
            offset_2 = 0;
        }
        if offset_1 as usize > max_rep {
            offset_saved1 = offset_1;
            offset_1 = 0;
        }
    }

    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut state = ColumnState {
        data,
        hash_log: params.hash_log,
        chain_log: params.chain_log,
        window_log: params.window_log,
        search_log: params.search_log,
        hash_table: vec![0usize; 1usize << params.hash_log],
        chain_table: vec![0usize; 1usize << params.chain_log],
        next_to_update: 0,
        lazy_skipping: false,
    };

    while ip < ilimit {
        let mut match_length = 0usize;
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = ip + 1;

        // check repCode (noDict)
        if offset_1 > 0
            && ip + 1 >= offset_1 as usize
            && read_le32(data, ip + 1 - offset_1 as usize) == read_le32(data, ip + 1)
        {
            match_length = count_match(data, ip + 1 + 4, ip + 1 + 4 - offset_1 as usize, iend) + 4;
            // depth == 0: store immediately
            let lit_length = start - anchor;
            literals.extend_from_slice(&data[anchor..start]);
            sequences.push(CompressSeq {
                literals_length: u32::try_from(lit_length).map_err(|_| Error::InvalidBlock)?,
                off_base: 1,
                match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
            });
            anchor = start + match_length;
            ip = anchor;
            if state.lazy_skipping {
                state.lazy_skipping = false;
            }
            // immediate repcode drain (noDict)
            while ip <= ilimit
                && offset_2 > 0
                && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_2 as usize))
            {
                let drain_length = count_match(data, ip + 4, ip + 4 - offset_2 as usize, iend) + 4;
                std::mem::swap(&mut offset_2, &mut offset_1);
                sequences.push(CompressSeq {
                    literals_length: 0,
                    off_base: 1,
                    match_length: u32::try_from(drain_length).map_err(|_| Error::InvalidBlock)?,
                });
                ip += drain_length;
                anchor = ip;
            }
            continue;
        }

        // first search (depth 0)
        let (ml, offbase_found) = state.hc_find_best_match(ip, iend, 3, mls);
        if ml > match_length {
            match_length = ml;
            start = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            state.lazy_skipping = step > K_LAZY_SKIPPING_STEP;
            continue;
        }

        // catch up: extend the match backward
        if offbase_is_offset(offbase) {
            let offset = offbase_to_offset(offbase);
            while start > anchor
                && start - offset as usize > 0
                && data[start - 1] == data[start - offset as usize - 1]
            {
                start -= 1;
                match_length += 1;
            }
            offset_2 = offset_1;
            offset_1 = offset;
        }

        // store sequence
        let lit_length = start - anchor;
        literals.extend_from_slice(&data[anchor..start]);
        sequences.push(CompressSeq {
            literals_length: u32::try_from(lit_length).map_err(|_| Error::InvalidBlock)?,
            off_base: offbase,
            match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
        });
        anchor = start + match_length;
        ip = anchor;
        if state.lazy_skipping {
            state.lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        while ip <= ilimit
            && offset_2 > 0
            && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_2 as usize))
        {
            let drain_length = count_match(data, ip + 4, ip + 4 - offset_2 as usize, iend) + 4;
            std::mem::swap(&mut offset_2, &mut offset_1);
            sequences.push(CompressSeq {
                literals_length: 0,
                off_base: 1,
                match_length: u32::try_from(drain_length).map_err(|_| Error::InvalidBlock)?,
            });
            ip += drain_length;
            anchor = ip;
        }
    }

    // Return the last literals size (pending run) — not stored in seqs.
    let _ = offset_saved1;
    let _ = offset_saved2;

    literals.extend_from_slice(&data[anchor..iend]);
    Ok((literals, sequences))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode a hex string.
    fn hex_decode(hex: &str) -> Vec<u8> {
        hex.as_bytes()
            .chunks(2)
            .filter_map(|pair| {
                let s = std::str::from_utf8(pair).ok()?;
                u8::from_str_radix(s, 16).ok()
            })
            .collect()
    }

    /// The C reference fixture, generated by `target/zstd-ref/greedy_probe.c`
    /// on a 128-KiB deterministic block (splitmix64 seed 0x5EED, 4096-byte
    /// block repeated 32 times with a trailing u32 counter per block),
    /// params: W17 / chainLog=15 / hashLog=16 / searchLog=2 / minMatch=5 /
    /// strategy=greedy, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../tests/data/greedy/greedy-w17.txt");

    #[test]
    fn greedy_matches_c_reference_fixture() {
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::Greedy,
        };
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        // Parse fixture.
        let mut litbytes = String::new();
        let mut lastlitbytes = String::new();
        let mut expected_seqs = Vec::new();
        for line in FIXTURE.lines() {
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = hex.to_string();
            } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
                lastlitbytes = hex.to_string();
            } else if let Some(rest) = line.strip_prefix("seq ") {
                // "lit=N off=N ml=M"
                let mut lit = 0u32;
                let mut off = 0u32;
                let mut ml = 0u32;
                for part in rest.split(' ') {
                    if let Some(v) = part.strip_prefix("lit=") {
                        lit = v.parse().expect("lit");
                    } else if let Some(v) = part.strip_prefix("off=") {
                        off = v.parse().expect("off");
                    } else if let Some(v) = part.strip_prefix("ml=") {
                        ml = v.parse().expect("ml");
                    }
                }
                expected_seqs.push((lit, off, ml));
            }
        }

        let (literals, sequences) =
            greedy_sequences(&data, &params).expect("greedy should succeed");

        // Sequences: litLength / offBase / matchLength must match the C reference.
        assert_eq!(
            sequences.len(),
            expected_seqs.len(),
            "sequence count must match the C reference"
        );
        for (seq, &(lit, off, ml)) in sequences.iter().zip(expected_seqs.iter()) {
            assert_eq!(seq.literals_length, lit, "literals length");
            assert_eq!(seq.off_base, off, "offBase");
            assert_eq!(seq.match_length, ml, "match length");
        }

        // Literal bytes: stored literals (concatenation of all litLengths)
        // plus the final pending run.
        let expected_lits = hex_decode(&litbytes);
        let expected_lits_len = expected_lits.len();
        let expected_last = hex_decode(&lastlitbytes);
        let mut expected_bytes = expected_lits;
        expected_bytes.extend_from_slice(&expected_last);
        assert_eq!(
            literals, expected_bytes,
            "literal bytes (stored + final run)"
        );

        // The stored literals total should match the sum of literals lengths.
        let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        assert_eq!(stored, expected_lits_len, "stored literals byte count");
    }

    #[test]
    fn greedy_tiny_block_returns_literals_only() {
        // A block smaller than the 8-byte ilimit window yields all literals
        // (mirrors the C reference's raw-fallback path).
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::Greedy,
        };
        let data = b"abcdefghij";
        let (literals, sequences) = greedy_sequences(data, &params).expect("greedy should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences.len(), 0);
    }
}
