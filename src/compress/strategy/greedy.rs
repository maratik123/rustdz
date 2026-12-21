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

use crate::common::{count_match, highbit32, offset_to_offbase, read_ne32, try_offbase_to_offset};
use crate::error::Error;

use crate::compress::hash_table::hash_ptr;
use crate::compress::match_common::{
    drain_repcodes, emit_sequence, initial_repcode_fixup, repcode_first_match, repcode_match_at,
};
use crate::compress::params::CParams;
use crate::compress::sequences::CompressSeq;

pub(crate) const K_SEARCH_STRENGTH: usize = 8;
pub(crate) const K_LAZY_SKIPPING_STEP: usize = 8;

/// Depth-1 gain approximation: `len * factor - highbit32(offBase) + base`.
pub(crate) fn gain(len: usize, factor: i32, offbase: u32, base: i32) -> Result<i32, Error> {
    let len_i = i32::try_from(len).map_err(|_| Error::InvalidBlock)?;
    Ok(len_i * factor - i32::try_from(highbit32(offbase)).unwrap_or(0) + base)
}

/// Repcode-based check at `ip` inside a lazy depth loop: seeds `match_length`
/// and `offbase`/`start` if the rep match at `ip` wins. Used by the lazy
/// and lazy2 matchfinders' depth-1 loop.
pub(crate) fn lazy_repcode_at(
    data: &[u8],
    ip: usize,
    offset_1: u32,
    iend: usize,
    match_length: &mut usize,
    offbase: &mut u32,
    start: &mut usize,
) -> Result<(), Error> {
    let ml_rep = repcode_match_at(data, ip, offset_1, iend);
    if ml_rep > 0 {
        let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 3;
        let gain1 = gain(*match_length, 3, *offbase, 1)?;
        if ml_rep >= 4 && gain2 > gain1 {
            *match_length = ml_rep;
            *offbase = 1;
            *start = ip;
        }
    }
    Ok(())
}

/// Back-track an offset-based match toward `anchor` and rotate the rep-history
/// offsets. Shared by `lazy_catch_up` and `catch_up_and_store`.
const fn backtrack_offset_match(
    data: &[u8],
    anchor: usize,
    start: &mut usize,
    offbase: u32,
    match_length: &mut usize,
    offsets: &mut [u32; 2],
) {
    if let Some(offset) = try_offbase_to_offset(offbase) {
        while *start > anchor
            && *start - offset as usize > 0
            && data[*start - 1] == data[*start - offset as usize - 1]
        {
            *start -= 1;
            *match_length += 1;
        }
        offsets[1] = offsets[0];
        offsets[0] = offset;
    }
}

/// Catch-up block at the end of a lazy depth loop: back-track an offset-based
/// match toward `anchor` and rotate the rep-history offsets.
pub(crate) const fn lazy_catch_up(
    data: &[u8],
    anchor: usize,
    start: &mut usize,
    offbase: u32,
    match_length: &mut usize,
    offset: &mut [u32; 2],
) {
    backtrack_offset_match(data, anchor, start, offbase, match_length, offset);
}

/// Store context for the catch-up-and-store arm.
pub(crate) struct StoreCtx<'a> {
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
    data: &'a [u8],
    anchor: usize,
    start: &'a mut usize,
    offbase: u32,
    match_length: &'a mut usize,
    offset: &'a mut [u32; 2],
}

/// Catches an offset-based match backward up to `anchor`, keeping the rep
/// history in sync, then stores the sequence. Returns the new `anchor`.
pub(crate) fn catch_up_and_store(ctx: &mut StoreCtx<'_>) -> Result<usize, Error> {
    backtrack_offset_match(
        ctx.data,
        ctx.anchor,
        ctx.start,
        ctx.offbase,
        ctx.match_length,
        ctx.offset,
    );
    emit_sequence(
        ctx.literals,
        ctx.sequences,
        ctx.data,
        ctx.anchor,
        *ctx.start,
        ctx.offbase,
        *ctx.match_length,
    )
}

/// Column-based chain table matchfinder state, mirroring C `ZSTD_MatchState_t`
/// fields used by `search_hashChain`.
pub(crate) struct ColumnState<'a> {
    pub data: &'a [u8],
    pub hash_log: u8,
    pub chain_log: u8,
    pub hash_table: &'a mut Vec<u32>,
    pub chain_table: &'a mut Vec<u32>,
    pub next_to_update: usize,
    pub lazy_skipping: bool,
    pub window_log: u8,
    pub search_log: u8,
}

impl<'a> ColumnState<'a> {
    /// Builds a fresh column state: search tables sized off the params and
    /// zeroed counters, mirroring the C reference's state reset per block.
    pub(crate) fn new(
        data: &'a [u8],
        params: &CParams,
        hash_table: &'a mut Vec<u32>,
        chain_table: &'a mut Vec<u32>,
    ) -> Self {
        hash_table.clear();
        hash_table.resize(1usize << params.hash_log.get(), 0);
        chain_table.clear();
        chain_table.resize(1usize << params.chain_log.get(), 0);
        Self {
            data,
            hash_log: params.hash_log.get(),
            chain_log: params.chain_log.get(),
            window_log: params.window_log.get(),
            search_log: params.search_log.get(),
            hash_table,
            chain_table,
            next_to_update: 0,
            lazy_skipping: false,
        }
    }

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
    pub(crate) fn insert_and_find_first_index(&mut self, ip: usize, mls: u8) -> usize {
        let target = ip; // base is istart; positions are relative
        let mask = self.chain_mask();
        let mut idx = self.next_to_update;
        while idx < target {
            let h = hash_ptr(&self.data[idx..], self.hash_log, mls);
            self.chain_table[idx & mask] = self.hash_table[h as usize];
            self.hash_table[h as usize] = u32::try_from(idx).unwrap_or(u32::MAX);
            idx += 1;
            if self.lazy_skipping {
                break;
            }
        }
        self.next_to_update = target;
        let h = hash_ptr(&self.data[ip..], self.hash_log, mls);
        self.hash_table[h as usize] as usize
    }

    /// Mirrors C `ZSTD_HcFindBestMatch` (column path). Returns the match length
    /// and the offset as an offBase (or `u32::MAX` sentinel when nothing improved).
    pub(crate) fn hc_find_best_match(
        &mut self,
        ip: usize,
        i_limit: usize,
        ml_init: usize,
        mls: u8,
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
        let min_chain = curr.saturating_sub(self.chain_size());
        let mut nb_attempts = 1usize << self.search_log;
        let mut ml = ml_init;
        let mut offbase_found = u32::MAX;

        let mut match_index = self.insert_and_find_first_index(curr, mls);

        // Hoist loop invariants: data/chain_table slices, masks and limits.
        let data = self.data;
        let chain_table = self.chain_table.as_slice();
        let chain_mask = self.chain_mask();
        let mut end_byte: Option<u8> = data.get(ip + ml).copied();

        while match_index >= low_limit && nb_attempts > 0 {
            // End-byte check before read_ne32/count_match: a match longer than ml
            // requires byte at position ml to match; skip the candidate otherwise.
            if let Some(eb) = end_byte
                && data.get(match_index + ml) != Some(&eb)
            {
                if match_index <= min_chain {
                    break;
                }
                match_index = chain_table[match_index & chain_mask] as usize;
                nb_attempts -= 1;
                continue;
            }
            let mut current_ml = 0usize;
            // Column path: match = base + match_index, no dict.
            let match_pos = base + match_index;
            if read_ne32(data, match_pos + ml - 3) == read_ne32(data, ip + ml - 3) {
                current_ml = count_match(data, ip, match_pos, i_limit);
            }
            if current_ml > ml {
                ml = current_ml;
                end_byte = data.get(ip + ml).copied();
                offbase_found =
                    offset_to_offbase(u32::try_from(curr - match_index).unwrap_or(u32::MAX));
                if ip + current_ml == i_limit {
                    break; // best possible, avoids read overflow
                }
            }
            if match_index <= min_chain {
                break;
            }
            match_index = chain_table[match_index & chain_mask] as usize;
            nb_attempts -= 1;
        }
        (ml, offbase_found)
    }
}

/// Greedy matchfinder: ported `ZSTD_compressBlock_greedy`.
/// Returns `(literals, sequences)` where literals include the final pending
/// literal run, mirroring the Fast/DoubleFast scaffold contract.
pub(crate) fn greedy_sequences(
    data: &[u8],
    params: &CParams,
    hash_table: &mut Vec<u32>,
    chain_table: &mut Vec<u32>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let total = data.len();
    let mls = params.min_match.get().clamp(4, 6);
    let window_size = 1usize << params.window_log.get();
    let iend = total;
    let ilimit = iend.saturating_sub(8);
    let anchor_start = 0usize;
    let mut anchor = anchor_start;

    // Initial noDict fixup (before the match loop). The ip starts at 1.
    let mut ip = 1usize; // ip += (dictAndPrefixLength == 0)
    let mut offset = initial_repcode_fixup(window_size, ip);

    let mut state = ColumnState::new(data, params, hash_table, chain_table);

    while ip < ilimit {
        let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
        let mut start = ip + 1;

        // check repCode (noDict)
        let mut match_length = repcode_first_match(data, ip, offset[0], iend);
        if match_length > 0 {
            // depth == 0: store immediately
            anchor = emit_sequence(literals, sequences, data, anchor, start, 1, match_length)?;
            ip = anchor;
            if state.lazy_skipping {
                state.lazy_skipping = false;
            }
            // immediate repcode drain (noDict)
            ip = drain_repcodes(data, ilimit, iend, ip, &mut offset, sequences)?;
            anchor = ip;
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

        anchor = catch_up_and_store(&mut StoreCtx {
            literals,
            sequences,
            data,
            anchor,
            start: &mut start,
            offbase,
            match_length: &mut match_length,
            offset: &mut offset,
        })?;
        ip = anchor;
        if state.lazy_skipping {
            state.lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(data, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&data[anchor..iend]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU8;

    use super::*;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    /// The C reference fixture, generated by `target/zstd-ref/greedy_probe.c`
    /// on a 128-KiB deterministic block (splitmix64 seed 0x5EED, 4096-byte
    /// block repeated 32 times with a trailing u32 counter per block),
    /// params: W17 / chainLog=15 / hashLog=16 / searchLog=2 / minMatch=5 /
    /// strategy=greedy, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../../tests/data/greedy/greedy-w17.txt");

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn greedy_matches_c_reference_fixture() {
        let params = CParams {
            window_log: NonZeroU8::new(17).unwrap(),
            chain_log: NonZeroU8::new(15).unwrap(),
            hash_log: NonZeroU8::new(16).unwrap(),
            search_log: NonZeroU8::new(2).unwrap(),
            min_match: NonZeroU8::new(5).unwrap(),
            target_length: 0,
            strategy: crate::parameters::Strategy::Greedy,
        };
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        greedy_sequences(
            &data,
            &params,
            &mut hash_table,
            &mut chain_table,
            &mut literals,
            &mut sequences,
        )
        .expect("greedy should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[test]
    fn greedy_tiny_block_returns_literals_only() {
        // A block smaller than the 8-byte ilimit window yields all literals
        // (mirrors the C reference's raw-fallback path).
        let params = CParams {
            window_log: NonZeroU8::new(17).unwrap(),
            chain_log: NonZeroU8::new(15).unwrap(),
            hash_log: NonZeroU8::new(16).unwrap(),
            search_log: NonZeroU8::new(2).unwrap(),
            min_match: NonZeroU8::new(5).unwrap(),
            target_length: 0,
            strategy: crate::parameters::Strategy::Greedy,
        };
        let data = b"abcdefghij";
        let mut hash_table = Vec::new();
        let mut chain_table = Vec::new();
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        greedy_sequences(
            data,
            &params,
            &mut hash_table,
            &mut chain_table,
            &mut literals,
            &mut sequences,
        )
        .expect("greedy should succeed");
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }
}
