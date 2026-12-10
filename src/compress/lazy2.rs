//! Lazy2 matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `depth=2`,
//! `search_hashChain`, `ZSTD_noDict`), i.e. the column-based hash-chain
//! matchfinder with depth-2 laziness.
//!
//! Differences from the greedy port (`greedy.rs`, depth=0):
//! - The repcode check at the top of the loop does not store immediately
//!   (C: `if (depth==0) goto _storeSequence`); instead it seeds `match_length`
//!   and the first search may overwrite it.
//! - A depth-1 inner loop re-searches one byte ahead (`ip++`) while the
//!   depth-1 gain (`ml*4 - highbit(offBase)`) beats the current solution
//!   (`matchLength*4 - highbit(offBase) + 4`), then breaks and stores.
//! - After the depth-1 search fails to improve, a depth-2 step re-searches one
//!   byte ahead again (`ip++`): repcode with `ml*4` vs.
//!   `matchLength*4 - highbit(offBase) + 1`, plain search with `ml*4 -
//!   highbit(offBase)` vs. `matchLength*4 - highbit(offBase) + 7`.
//!
//! Sequence store happens once per iteration (via the `_storeSequence` path),
//! after catch-up; the immediate repcode drain is unchanged.

use crate::error::Error;

use super::greedy::{
    ColumnState, K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, REP_START_1, REP_START_2, count_match,
    offbase_is_offset, offbase_to_offset, read_le32,
};
use super::params::CParams;
use super::sequences::CompressSeq;

/// Mirrors C `ZSTD_highbit32` (val != 0 guaranteed by callers; we treat 0 as 0).
const fn highbit32(val: u32) -> u32 {
    if val == 0 { 0 } else { val.ilog2() }
}

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> Result<i32, Error> {
    let len_i = i32::try_from(len).map_err(|_| Error::InvalidBlock)?;
    Ok(len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base)
}

/// Lazy2 matchfinder: ported `ZSTD_compressBlock_lazy_generic` with `depth=2`.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the greedy port contract.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C reference structure one-to-one"
)]
pub(crate) fn lazy2_sequences(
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

    // Initial noDict fixup (before the match loop). ip starts at 1.
    let mut ip = 1usize;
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

        // repcode check (noDict). depth!=0: does NOT store immediately.
        if offset_1 > 0 && read_le32(data, ip + 1 - offset_1 as usize) == read_le32(data, ip + 1) {
            match_length = count_match(data, ip + 1 + 4, ip + 1 + 4 - offset_1 as usize, iend) + 4;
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

        // depth>=1 lazy loop: find a better solution ahead of ip
        while ip < ilimit {
            ip += 1;
            // repcode search at ip
            if offset_1 > 0
                && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_1 as usize))
            {
                let ml_rep = count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4;
                let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 3;
                let gain1 = gain(match_length, 3, offbase, 1)?;
                if ml_rep >= 4 && gain2 > gain1 {
                    match_length = ml_rep;
                    offbase = 1;
                    start = ip;
                }
            }
            // search at ip
            let (ml2, ofb_candidate) = state.hc_find_best_match(ip, iend, 3, mls);
            let gain2 = gain(
                ml2,
                4,
                if ofb_candidate == u32::MAX {
                    999_999_999
                } else {
                    ofb_candidate
                },
                0,
            )?;
            let gain1 = gain(match_length, 4, offbase, 4)?;
            if ml2 >= 4 && gain2 > gain1 {
                match_length = ml2;
                offbase = ofb_candidate;
                start = ip;
                continue;
            }

            // depth==2: one extra step inside the same loop
            if ip < ilimit {
                ip += 1;
                // repcode search at ip
                if offset_1 > 0
                    && read_le32(data, ip) == read_le32(data, ip.saturating_sub(offset_1 as usize))
                {
                    let ml_rep = count_match(data, ip + 4, ip + 4 - offset_1 as usize, iend) + 4;
                    let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 4;
                    let gain1 = gain(match_length, 4, offbase, 1)?;
                    if ml_rep >= 4 && gain2 > gain1 {
                        match_length = ml_rep;
                        offbase = 1;
                        start = ip;
                    }
                }
                // search at ip
                let (ml2, ofb_candidate) = state.hc_find_best_match(ip, iend, 3, mls);
                let gain2 = gain(
                    ml2,
                    4,
                    if ofb_candidate == u32::MAX {
                        999_999_999
                    } else {
                        ofb_candidate
                    },
                    0,
                )?;
                let gain1 = gain(match_length, 4, offbase, 7)?;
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

    /// The C reference fixture, generated by `target/zstd-ref/lazy2_probe.c`
    /// on the same 128-KiB deterministic block as the greedy fixture
    /// (splitmix64 seed 0x5EED), params: W17 / chainLog=15 / hashLog=16 /
    /// searchLog=2 / minMatch=5 / strategy=lazy2, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../tests/data/lazy2/lazy2-w17.txt");

    #[test]
    fn lazy2_matches_c_reference_fixture() {
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::Lazy2,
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

        let (literals, sequences) = lazy2_sequences(&data, &params).expect("lazy2 should succeed");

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
    fn lazy2_tiny_block_returns_literals_only() {
        let params = CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: crate::compress::params::Strategy::Lazy2,
        };
        let data = b"abcdefghij";
        let (literals, sequences) = lazy2_sequences(data, &params).expect("lazy2 should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences.len(), 0);
    }
}
