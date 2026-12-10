//! `BtLazy2` matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_btlazy2` (`zstd_lazy.c`, `search_binaryTree`, `depth=2`,
//! `ZSTD_noDict`).
//!
//! The strategy uses the tree-based DUBT matchfinder (not the column hash-chain
//! path used by greedy/lazy/lazy2): positions from `next_to_update` to `ip`
//! are inserted into the binary tree (`ZSTD_updateDUBT`), the tree is sorted
//! and searched (`ZSTD_DUBT_findBestMatch`), and the caller wraps it in the
//! depth-2 lazy loop (`ZSTD_compressBlock_lazy_generic`, `depth=2`,
//! `ZSTD_noDict`). The chain table for the tree holds one pair
//! `[nextCandidate, unsortedMark]` per bucket, like the column path.
//!
//! Repcodes: `rep[0] = 1`, `rep[1] = 4` (`repStartValue`). Sequences carry raw C
//! `offBase` values (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::error::Error;

use super::greedy::{
    K_SEARCH_STRENGTH, REP_START_1, REP_START_2, count_match, offbase_is_offset, offbase_to_offset,
    read_le32,
};
use super::hash_table::hash_ptr;
use super::params::CParams;
use super::sequences::CompressSeq;

/// Mirrors C `OFFSET_TO_OFFBASE`: plain offsets are stored as `offset + 3`.
const fn offset_to_offbase(offset: u32) -> u32 {
    offset + 3
}

/// Mirrors C `ZSTD_DUBT_UNSORTED_MARK` (for the btlazy2 strategy, the unsorted
/// mark is encoded as `1`).
const ZSTD_DUBT_UNSORTED_MARK: u32 = 1;

/// Mirrors C `ZSTD_highbit32` (`val != 0` guaranteed by callers; we treat 0 as 0).
const fn highbit32(val: u32) -> u32 {
    if val == 0 { 0 } else { val.ilog2() }
}

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> i32 {
    let len_i = i32::try_from(len).unwrap_or(i32::MAX);
    len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base
}

/// noDict lowest-match-index helper: mirrors `ZSTD_getLowestMatchIndex`
/// (`lowLimit=0`, no dictionary) with the row path convention.
const fn window_low_local(curr: usize, max_distance: usize, valid: usize) -> usize {
    if curr - valid > max_distance {
        curr - max_distance
    } else {
        valid
    }
}

/// Binary-tree state shared between the DUBT insertion and the search.
struct BTState<'a> {
    data: &'a [u8],
    hash_log: u32,
    chain_log: u32,
    window_log: u32,
    search_log: u32,
    hash_table: Vec<u32>,
    chain_table: Vec<u32>, // 2*(1<<(chainLog-1)) entries
    next_to_update: usize,
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "block positions are always < 2^24 (128 KiB blocks)"
)]
impl BTState<'_> {
    const fn bt_mask(&self) -> usize {
        (1usize << (self.chain_log - 1)) - 1
    }

    const fn max_distance(&self) -> usize {
        1usize << self.window_log
    }

    /// Mirrors C `ZSTD_updateDUBT`: insert all positions from `next_to_update`
    /// up to (but not including) `target`.
    fn update_ds(&mut self, target: usize, mls: u32) {
        let bt_mask = self.bt_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx..], self.hash_log, mls) as usize;
            let match_index = self.hash_table[h];
            let next_candidate_idx = 2 * (idx & bt_mask);
            let sort_mark_idx = next_candidate_idx + 1;
            self.hash_table[h] = idx as u32;
            self.chain_table[next_candidate_idx] = match_index;
            self.chain_table[sort_mark_idx] = ZSTD_DUBT_UNSORTED_MARK;
            idx += 1;
        }
        self.next_to_update = target;
    }

    /// Mirrors C `ZSTD_insertDUBT1` (noDict): sort one already inserted but
    /// unsorted position `curr`.
    fn insert_ds1(&mut self, curr: usize, iend: usize, mut nb_compares: u32, bt_low: usize) {
        let bt_mask = self.bt_mask();
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut match_index = self.chain_table[smaller_ptr];
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let max_distance = self.max_distance();
        let window_valid = 0usize;
        let window_low = window_low_local(curr, max_distance, window_valid);
        while nb_compares > 0 && match_index as usize > window_low {
            nb_compares -= 1;
            let next_ptr = 2 * (match_index as usize & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                curr + match_length,
                match_index as usize + match_length,
                iend,
            );
            if curr + match_length == iend {
                break;
            }
            if self.data[match_index as usize + match_length] < self.data[curr + match_length] {
                // match is smaller than current
                self.chain_table[smaller_ptr] = match_index;
                common_smaller = match_length;
                if match_index as usize <= bt_low {
                    smaller_ptr = usize::MAX; // &dummy32
                    break;
                }
                smaller_ptr = next_ptr + 1;
                match_index = self.chain_table[next_ptr + 1];
            } else {
                // match is larger than current
                self.chain_table[larger_ptr] = match_index;
                common_larger = match_length;
                if match_index as usize <= bt_low {
                    larger_ptr = usize::MAX; // &dummy32
                    break;
                }
                larger_ptr = next_ptr;
                match_index = self.chain_table[next_ptr];
            }
        }
        if smaller_ptr != usize::MAX {
            self.chain_table[smaller_ptr] = 0;
        }
        if larger_ptr != usize::MAX {
            self.chain_table[larger_ptr] = 0;
        }
    }

    /// Mirrors C `ZSTD_DUBT_findBestMatch` (noDict). Returns the match length
    /// and the updated offBase (only overwritten on improvement).
    fn find_best_match(
        &mut self,
        ip: usize,
        iend: usize,
        mls: u32,
        mut off_base_found: u32,
    ) -> (usize, u32) {
        let h = hash_ptr(&self.data[ip..], self.hash_log, mls) as usize;
        let mut match_index = self.hash_table[h] as usize;
        let curr = ip; // base is istart; positions are relative
        let max_distance = self.max_distance();
        let window_valid = 0usize;
        let window_low = window_low_local(curr, max_distance, window_valid);

        let bt_mask = self.bt_mask();
        let bt_low = curr.saturating_sub(bt_mask);
        let unsort_limit = bt_low.max(window_low);

        let mut next_candidate_idx = 2 * (match_index & bt_mask);
        let mut unsorted_mark_idx = next_candidate_idx + 1;
        let mut nb_compares = 1usize << self.search_log;
        let mut nb_candidates = nb_compares;
        let mut previous_candidate = 0usize;

        // reach end of unsorted candidates list
        while match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx] == ZSTD_DUBT_UNSORTED_MARK
            && nb_candidates > 1
        {
            self.chain_table[unsorted_mark_idx] = previous_candidate as u32;
            previous_candidate = match_index;
            match_index = self.chain_table[next_candidate_idx] as usize;
            next_candidate_idx = 2 * (match_index & bt_mask);
            unsorted_mark_idx = next_candidate_idx + 1;
            nb_candidates -= 1;
        }

        // nullify last candidate if it's still unsorted
        if match_index > unsort_limit
            && self.chain_table[unsorted_mark_idx] == ZSTD_DUBT_UNSORTED_MARK
        {
            self.chain_table[next_candidate_idx] = 0;
            self.chain_table[unsorted_mark_idx] = 0;
        }

        // batch sort stacked candidates
        match_index = previous_candidate;
        while match_index > 0 {
            let next_candidate_idx_ptr = 2 * (match_index & bt_mask) + 1;
            let next_candidate_idx = self.chain_table[next_candidate_idx_ptr] as usize;
            self.insert_ds1(match_index, iend, nb_candidates as u32, bt_low);
            match_index = next_candidate_idx;
            nb_candidates += 1;
        }

        // find longest match
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let mut match_end_idx = curr + 8 + 1;
        let mut best_length = 0usize;

        match_index = self.hash_table[h] as usize;
        self.hash_table[h] = curr as u32;

        while nb_compares > 0 && match_index > window_low {
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            match_length += count_match(
                self.data,
                ip + match_length,
                match_index + match_length,
                iend,
            );
            if match_length > best_length {
                if match_length > match_end_idx - match_index {
                    match_end_idx = match_index + match_length;
                }
                if 4 * i32::try_from(match_length - best_length).unwrap_or(i32::MAX)
                    > i32::try_from(highbit32((curr - match_index + 1) as u32)).unwrap_or(0)
                        - i32::try_from(highbit32(off_base_found)).unwrap_or(0)
                {
                    best_length = match_length;
                    off_base_found = offset_to_offbase((curr - match_index) as u32);
                }
                if ip + match_length == iend {
                    break;
                }
            }
            if self.data[match_index + match_length] < self.data[ip + match_length] {
                // match is smaller than current
                self.chain_table[smaller_ptr] = match_index as u32;
                common_smaller = match_length;
                if match_index <= bt_low {
                    smaller_ptr = usize::MAX; // &dummy32
                    break;
                }
                smaller_ptr = next_ptr + 1;
                match_index = self.chain_table[next_ptr + 1] as usize;
            } else {
                // match is larger than current
                self.chain_table[larger_ptr] = match_index as u32;
                common_larger = match_length;
                if match_index <= bt_low {
                    larger_ptr = usize::MAX; // &dummy32
                    break;
                }
                larger_ptr = next_ptr;
                match_index = self.chain_table[next_ptr] as usize;
            }
            nb_compares -= 1;
        }

        if smaller_ptr != usize::MAX {
            self.chain_table[smaller_ptr] = 0;
        }
        if larger_ptr != usize::MAX {
            self.chain_table[larger_ptr] = 0;
        }

        // ensure nextToUpdate is increased
        self.next_to_update = match_end_idx - 8;
        (best_length, off_base_found)
    }

    /// Mirrors C `ZSTD_BtFindBestMatch`. If `ip` is in the skipped area, returns 0.
    fn bt_find_best_match(
        &mut self,
        ip: usize,
        iend: usize,
        mls: u32,
        off_base_found: u32,
    ) -> (usize, u32) {
        if ip < self.next_to_update {
            return (0, off_base_found);
        }
        self.update_ds(ip, mls);
        self.find_best_match(ip, iend, mls, off_base_found)
    }
}

/// `BtLazy2` matchfinder: ported `ZSTD_compressBlock_btlazy2`.
/// Returns `(literals, sequences)` mirroring the greedy port contract.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C reference structure one-to-one"
)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "offsets and block positions are < 2^24"
)]
pub(crate) fn btlazy2_sequences(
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

    let mut ip = 1usize; // dictAndPrefixLength == 0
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
    let mut state = BTState {
        data,
        hash_log: params.hash_log,
        chain_log: params.chain_log,
        window_log: params.window_log,
        search_log: params.search_log,
        hash_table: vec![0u32; 1usize << params.hash_log],
        chain_table: vec![0u32; 1usize << params.chain_log],
        next_to_update: 0,
    };

    while ip < ilimit {
        let mut match_length = 0usize;
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = ip + 1;

        // repcode check (noDict). depth!=0: does NOT store immediately.
        if offset_1 > 0 && read_le32(data, ip + 1 - offset_1 as usize) == read_le32(data, ip + 1) {
            match_length = count_match(data, ip + 1 + 4, ip + 1 + 4 - offset_1 as usize, iend) + 4;
        }

        // first search (depth 0)
        let (ml, offbase_found) = state.bt_find_best_match(ip, iend, mls, 999_999_999);
        if ml > match_length {
            match_length = ml;
            start = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            continue;
        }

        // depth>=1 lazy loop
        while ip < ilimit {
            ip += 1;
            // repcode search at ip
            if offset_1 > 0
                && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_1 as usize))
            {
                let ml_rep = count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4;
                let gain2 = i32::try_from(ml_rep).unwrap_or(i32::MAX) * 3;
                let gain1 = gain(match_length, 3, offbase, 1);
                if ml_rep >= 4 && gain2 > gain1 {
                    match_length = ml_rep;
                    offbase = 1;
                    start = ip;
                }
            }
            // search at ip
            let (ml2, ofb_candidate) = state.bt_find_best_match(ip, iend, mls, 999_999_999);
            let gain2 = gain(
                ml2,
                4,
                if ofb_candidate == u32::MAX {
                    999_999_999
                } else {
                    ofb_candidate
                },
                0,
            );
            let gain1 = gain(match_length, 4, offbase, 4);
            if ml2 >= 4 && gain2 > gain1 {
                match_length = ml2;
                offbase = ofb_candidate;
                start = ip;
                continue;
            }

            // depth==2: one extra step
            if ip < ilimit {
                ip += 1;
                if offset_1 > 0
                    && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_1 as usize))
                {
                    let ml_rep = count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4;
                    let gain2 = i32::try_from(ml_rep).unwrap_or(i32::MAX) * 4;
                    let gain1 = gain(match_length, 4, offbase, 1);
                    if ml_rep >= 4 && gain2 > gain1 {
                        match_length = ml_rep;
                        offbase = 1;
                        start = ip;
                    }
                }
                let (ml2, ofb_candidate) = state.bt_find_best_match(ip, iend, mls, 999_999_999);
                let gain2 = gain(
                    ml2,
                    4,
                    if ofb_candidate == u32::MAX {
                        999_999_999
                    } else {
                        ofb_candidate
                    },
                    0,
                );
                let gain1 = gain(match_length, 4, offbase, 7);
                if ml2 >= 4 && gain2 > gain1 {
                    match_length = ml2;
                    offbase = ofb_candidate;
                    start = ip;
                    continue;
                }
            }
            break;
        }

        // catch up (offset-based only)
        if offbase_is_offset(offbase) {
            let offset = offbase_to_offset(offbase) as usize;
            while start > anchor && start > offset && data[start - 1] == data[start - offset - 1] {
                start -= 1;
                match_length += 1;
            }
            offset_2 = offset_1;
            offset_1 = offset as u32;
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

    let _ = offset_saved1;
    let _ = offset_saved2;

    literals.extend_from_slice(&data[anchor..iend]);
    Ok((literals, sequences))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(hex: &str) -> Vec<u8> {
        hex.as_bytes()
            .chunks(2)
            .filter_map(|pair| {
                let s = std::str::from_utf8(pair).ok()?;
                u8::from_str_radix(s, 16).ok()
            })
            .collect()
    }

    const FIXTURE: &str = include_str!("../../tests/data/btlazy2/btlazy2-w17.txt");

    #[test]
    fn btlazy2_matches_c_reference_fixture() {
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::BtLazy2,
        };
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let mut litbytes = String::new();
        let mut lastlitbytes = String::new();
        let mut expected_seqs = Vec::new();
        for line in FIXTURE.lines() {
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = hex.to_string();
            } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
                lastlitbytes = hex.to_string();
            } else if let Some(rest) = line.strip_prefix("seq ") {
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
            btlazy2_sequences(&data, &params).expect("btlazy2 should succeed");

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

        let expected_lits = hex_decode(&litbytes);
        let expected_lits_len = expected_lits.len();
        let mut expected_bytes = expected_lits;
        expected_bytes.extend_from_slice(&hex_decode(&lastlitbytes));
        assert_eq!(
            literals, expected_bytes,
            "literal bytes (stored + final run)"
        );
        let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        assert_eq!(stored, expected_lits_len, "stored literals byte count");
    }

    #[test]
    fn btlazy2_tiny_block_returns_literals_only() {
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::BtLazy2,
        };
        let data = b"abcdefghij";
        let (literals, sequences) =
            btlazy2_sequences(data, &params).expect("btlazy2 should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences.len(), 0);
    }
}
