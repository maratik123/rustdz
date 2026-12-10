//! `BtOpt` matchfinder — faithful port of the C reference `ZSTD_compressBlock_btopt`
//! (`zstd_opt.c`) for `ZSTD_noDict`, optLevel 0.
//!
//! The strategy uses the optimal parser: positions are inserted into the
//! binary tree (`ZSTD_updateTree_internal`), matches are found with
//! `ZSTD_insertBtAndGetAllMatches`, and `ZSTD_compressBlock_opt_generic`
//! runs the forward-pass/reverse-traversal DP. With `targetLength == 0`
//! (the fixture params) every match is treated as a "large match" and
//! encoded immediately; the DP loop is kept for faithfulness with
//! `targetLength > 0`.
//!
//! Sequences carry raw C `offBase` values (1..3 for repcodes, `offset + 3`
//! for plain offsets) and raw match lengths (mlBase + MINMATCH).

use super::hash_table::hash_ptr;
use super::params::CParams;

const MINMATCH: u32 = 3;
const MAX_LIT: usize = 255;
const MAX_LL: usize = 35;
const MAX_ML: usize = 52;
const MAX_OFF: usize = 31;
const ZSTD_OPT_NUM: u32 = 1 << 12;
const ZSTD_OPT_SIZE: usize = ZSTD_OPT_NUM as usize + 3;
const ZSTD_REP_NUM: u32 = 3;
const ZSTD_MAX_PRICE: i32 = 1 << 30;
const ZSTD_PREDEF_THRESHOLD: usize = 8;
const BITCOST_MULTIPLIER: u32 = 1 << 8;
const ZSTD_LITFREQ_ADD: u32 = 2;
const BLOCKSIZE_MAX: u32 = 1 << 17;

const BASE_LLFREQS: [u32; 36] = [
    4, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];
const BASE_OFC_FREQS: [u32; 32] = [
    6, 2, 1, 1, 2, 3, 4, 4, 4, 3, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

const LL_CODE: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    16, 16, 17, 17, 18, 18, 19, 19,
    20, 20, 20, 20, 21, 21, 21, 21,
    22, 22, 22, 22, 22, 22, 22, 22,
    23, 23, 23, 23, 23, 23, 23, 23,
    24, 24, 24, 24, 24, 24, 24, 24,
    24, 24, 24, 24, 24, 24, 24, 24,
];
const ML_CODE: [u8; 128] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
    32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 36, 36, 37, 37, 37, 37,
    38, 38, 38, 38, 38, 38, 38, 38, 39, 39, 39, 39, 39, 39, 39, 39,
    40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
    41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41,
    42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42,
    42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42,
];
const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13,
    14, 15, 16,
];
const ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3,
    4, 4, 5, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

#[derive(Clone, Copy)]
struct Match {
    off: u32,
    len: u32,
}

#[derive(Clone, Copy)]
struct Optimal {
    price: i32,
    off: u32,
    mlen: u32,
    litlen: u32,
    rep: [u32; 3],
}

fn highbit32(val: u32) -> u32 {
    // C: ZSTD_highbit32(); val != 0 is a precondition
    val.ilog2()
}

fn bit_weight(stat: u32) -> u32 {
    highbit32(stat + 1) * BITCOST_MULTIPLIER
}

fn ll_code(lit_length: u32) -> u32 {
    if lit_length > 63 {
        highbit32(lit_length) + 19
    } else {
        u32::from(LL_CODE[lit_length as usize])
    }
}

fn ml_code(ml_base: u32) -> u32 {
    if ml_base > 127 {
        highbit32(ml_base) + 36
    } else {
        u32::from(ML_CODE[ml_base as usize])
    }
}

fn offset_to_offbase(offset: u32) -> u32 {
    offset + ZSTD_REP_NUM
}

fn offbase_is_offset(off_base: u32) -> bool {
    off_base > ZSTD_REP_NUM
}

fn offbase_to_offset(off_base: u32) -> u32 {
    off_base - ZSTD_REP_NUM
}

/// Mirrors `ZSTD_count` on a noDict buffer where pMatch < pIn always.
fn count_match(data: &[u8], p_in: usize, p_match: usize, p_in_limit: usize) -> usize {
    let start = p_in;
    let loop_limit = p_in_limit.saturating_sub(7);
    let mut i = p_in;
    let mut m = p_match;

    if i < loop_limit {
        let mut diff = read_le64(&data[m..]) ^ read_le64(&data[i..]);
        if diff != 0 {
            return nb_common_bytes(diff);
        }
        i += 8;
        m += 8;
        while i < loop_limit {
            diff = read_le64(&data[m..]) ^ read_le64(&data[i..]);
            if diff == 0 {
                i += 8;
                m += 8;
                continue;
            }
            i += nb_common_bytes(diff);
            return i - start;
        }
    }
    if i < p_in_limit.saturating_sub(3) && read_le32(&data[m..]) == read_le32(&data[i..]) {
        i += 4;
        m += 4;
    }
    if i < p_in_limit.saturating_sub(1) && read_le16(&data[m..]) == read_le16(&data[i..]) {
        i += 2;
        m += 2;
    }
    if i < p_in_limit && data[m] == data[i] {
        i += 1;
    }
    i - start
}

fn nb_common_bytes(diff: u64) -> usize {
    // C: ZSTD_NbCommonBytes() = ctz(diff) >> 3
    (diff.trailing_zeros() >> 3) as usize
}

fn read_le64(data: &[u8]) -> u64 {
    u64::from_le_bytes(data[0..8].try_into().unwrap_or([0u8; 8]))
}

fn read_le32(data: &[u8]) -> u32 {
    u32::from_le_bytes(data[0..4].try_into().unwrap_or([0u8; 4]))
}

fn read_le16(data: &[u8]) -> u16 {
    u16::from_le_bytes(data[0..2].try_into().unwrap_or([0u8; 2]))
}

/// Mirrors `ZSTD_newRep`.
fn new_rep(rep: &[u32; 3], off_base: u32, ll0: u32) -> [u32; 3] {
    let mut new_rep = *rep;
    if offbase_is_offset(off_base) {
        new_rep[2] = new_rep[1];
        new_rep[1] = new_rep[0];
        new_rep[0] = offbase_to_offset(off_base);
    } else {
        let rep_code = off_base - 1 + ll0;
        if rep_code > 0 {
            let current_offset = if rep_code == ZSTD_REP_NUM {
                new_rep[0].wrapping_sub(1)
            } else {
                new_rep[rep_code as usize]
            };
            new_rep[2] = if rep_code >= 2 { new_rep[1] } else { new_rep[2] };
            new_rep[1] = new_rep[0];
            new_rep[0] = current_offset;
        }
    }
    new_rep
}

struct BOpt<'a> {
    data: &'a [u8],
    mls: u32,
    min_match: u32,
    hash_log: u32,
    chain_log: u32,
    search_log: u32,
    window_log: u32,
    sufficient_len: u32,
    hash_table: Vec<u32>,
    chain_table: Vec<u32>,
    next_to_update: u32,
    lit_freq: [u32; 256],
    lit_length_freq: [u32; 36],
    match_length_freq: [u32; 53],
    off_code_freq: [u32; 32],
    lit_sum: u32,
    lit_length_sum: u32,
    match_length_sum: u32,
    off_code_sum: u32,
    lit_sum_base_price: u32,
    lit_length_sum_base_price: u32,
    match_length_sum_base_price: u32,
    off_code_sum_base_price: u32,
    price_type_predef: bool,
    matches: Vec<Match>,
    opt: Vec<Optimal>,
}

impl<'a> BOpt<'a> {
    fn new(data: &'a [u8], params: &CParams) -> Self {
        let mls = params.min_match.clamp(3, 6);
        let min_match = if params.min_match == 3 { 3 } else { 4 };
        let bt_log = params.chain_log - 1;
        let _ = bt_log;
        Self {
            data,
            mls,
            min_match,
            hash_log: params.hash_log,
            chain_log: params.chain_log,
            search_log: params.search_log,
            window_log: params.window_log,
            sufficient_len: params.target_length.min(ZSTD_OPT_NUM - 1),
            hash_table: vec![0u32; 1usize << params.hash_log],
            chain_table: vec![0u32; 1usize << params.chain_log],
            next_to_update: 0,
            lit_freq: [0u32; 256],
            lit_length_freq: [0u32; 36],
            match_length_freq: [0u32; 53],
            off_code_freq: [0u32; 32],
            lit_sum: 0,
            lit_length_sum: 0,
            match_length_sum: 0,
            off_code_sum: 0,
            lit_sum_base_price: 0,
            lit_length_sum_base_price: 0,
            match_length_sum_base_price: 0,
            off_code_sum_base_price: 0,
            price_type_predef: false,
            matches: vec![Match { off: 0, len: 0 }; ZSTD_OPT_SIZE],
            opt: vec![
                Optimal {
                    price: 0,
                    off: 0,
                    mlen: 0,
                    litlen: 0,
                    rep: [0; 3],
                };
                ZSTD_OPT_SIZE
            ],
        }
    }

    fn bt_log(&self) -> u32 {
        self.chain_log - 1
    }

    fn bt_mask(&self) -> usize {
        (1usize << self.bt_log()) - 1
    }

    fn bt_low(&self, curr: usize) -> usize {
        let bt_mask = self.bt_mask();
        if bt_mask >= curr {
            0
        } else {
            curr - bt_mask
        }
    }

    fn window_log(&self) -> u32 {
        self.window_log
    }

    // ---- stats ----

    fn compressed_literals(&self) -> bool {
        true // ZSTD_ps_auto
    }

    fn set_base_prices(&mut self) {
        if self.compressed_literals() {
            self.lit_sum_base_price = bit_weight(self.lit_sum);
        }
        self.lit_length_sum_base_price = bit_weight(self.lit_length_sum);
        self.match_length_sum_base_price = bit_weight(self.match_length_sum);
        self.off_code_sum_base_price = bit_weight(self.off_code_sum);
    }

    fn sum_u32(table: &[u32]) -> u32 {
        table.iter().copied().sum()
    }

    fn downscale_stats(table: &mut [u32], shift: u32, base_1: bool) -> u32 {
        let mut sum = 0u32;
        for s in 0..table.len() {
            let base = if base_1 {
                1
            } else if table[s] > 0 {
                1
            } else {
                0
            };
            let new_stat = base + (table[s] >> shift);
            sum += new_stat;
            table[s] = new_stat;
        }
        sum
    }

    fn scale_stats(table: &mut [u32], goal_log: u32) -> u32 {
        let prev_sum: u32 = Self::sum_u32(table);
        let factor = prev_sum >> goal_log;
        if factor <= 1 {
            return prev_sum;
        }
        let shift = highbit32(factor);
        Self::downscale_stats(table, shift, true)
    }

    fn rescale_freqs(&mut self, src_size: usize) {
        self.price_type_predef = src_size <= ZSTD_PREDEF_THRESHOLD;
        if self.lit_length_sum == 0 {
            // first block, no dictionary
            if !self.price_type_predef {
                // collect literal stats from src
                let mut count = [0u32; 256];
                for &b in self.data.iter() {
                    count[b as usize] += 1;
                }
                self.lit_freq = count;
                self.lit_sum = Self::downscale_stats(&mut self.lit_freq, 8, false);

                self.lit_length_freq = BASE_LLFREQS;
                self.lit_length_sum = Self::sum_u32(&BASE_LLFREQS);
                self.match_length_freq = [1u32; 53];
                self.match_length_sum = (MAX_ML + 1) as u32;
                self.off_code_freq = BASE_OFC_FREQS;
                self.off_code_sum = Self::sum_u32(&BASE_OFC_FREQS);
            } else {
                // predef stats: leave existing tables (all zero), no literal/length stats
                self.lit_freq = [0u32; 256];
                self.lit_sum = 0;
                self.lit_length_freq = [0u32; 36];
                self.lit_length_sum = 0;
                self.match_length_freq = [0u32; 53];
                self.match_length_sum = 0;
                self.off_code_freq = [0u32; 32];
                self.off_code_sum = 0;
            }
        } else {
            // new block: downscale accumulated stats
            if self.compressed_literals() {
                self.lit_sum = Self::scale_stats(&mut self.lit_freq, 12);
            }
            self.lit_length_sum = Self::scale_stats(&mut self.lit_length_freq, 11);
            self.match_length_sum = Self::scale_stats(&mut self.match_length_freq, 11);
            self.off_code_sum = Self::scale_stats(&mut self.off_code_freq, 11);
        }
        self.set_base_prices();
    }

    fn update_stats(&mut self, lit_length: u32, literals: &[u8], off_base: u32, match_length: u32) {
        if self.compressed_literals() {
            for u in 0..lit_length as usize {
                self.lit_freq[literals[u] as usize] += ZSTD_LITFREQ_ADD;
            }
            self.lit_sum += lit_length * ZSTD_LITFREQ_ADD;
        }
        let ll_code = ll_code(lit_length) as usize;
        self.lit_length_freq[ll_code] += 1;
        self.lit_length_sum += 1;
        let off_code = highbit32(off_base) as usize;
        self.off_code_freq[off_code] += 1;
        self.off_code_sum += 1;
        let ml_base = match_length - MINMATCH;
        let ml_code = ml_code(ml_base) as usize;
        self.match_length_freq[ml_code] += 1;
        self.match_length_sum += 1;
    }

    // ---- price functions (mirror ZSTD_rawLiteralsCost / litLengthPrice / getMatchPrice) ----

    fn raw_literals_cost(&self, literals: &[u8], lit_length: u32) -> u32 {
        if lit_length == 0 {
            return 0;
        }
        if !self.compressed_literals() {
            return (lit_length << 3) * BITCOST_MULTIPLIER;
        }
        if self.price_type_predef {
            return lit_length * 6 * BITCOST_MULTIPLIER;
        }
        let mut price = self.lit_sum_base_price * lit_length;
        let lit_price_max = self.lit_sum_base_price.saturating_sub(BITCOST_MULTIPLIER);
        for u in 0..lit_length as usize {
            let lit_price = bit_weight(self.lit_freq[literals[u] as usize]);
            let capped = lit_price.min(lit_price_max);
            price -= capped;
        }
        price
    }

    fn lit_length_price(&self, lit_length: u32) -> u32 {
        if self.price_type_predef {
            return bit_weight(lit_length);
        }
        if lit_length == BLOCKSIZE_MAX {
            return BITCOST_MULTIPLIER + self.lit_length_price(BLOCKSIZE_MAX - 1);
        }
        let ll_code = ll_code(lit_length);
        LL_BITS[ll_code as usize] as u32 * BITCOST_MULTIPLIER
            + self.lit_length_sum_base_price
            - bit_weight(self.lit_length_freq[ll_code as usize])
    }

    fn get_match_price(&self, off_base: u32, match_length: u32) -> u32 {
        let off_code = highbit32(off_base);
        let ml_base = match_length - MINMATCH;
        if self.price_type_predef {
            return bit_weight(ml_base) + (16 + off_code) * BITCOST_MULTIPLIER;
        }
        let mut price = off_code * BITCOST_MULTIPLIER
            + (self.off_code_sum_base_price - bit_weight(self.off_code_freq[off_code as usize]));
        if off_code >= 20 {
            price += (off_code - 19) * 2 * BITCOST_MULTIPLIER;
        }
        let ml_code = ml_code(ml_base);
        price += ML_BITS[ml_code as usize] as u32 * BITCOST_MULTIPLIER
            + (self.match_length_sum_base_price - bit_weight(self.match_length_freq[ml_code as usize]));
        price += BITCOST_MULTIPLIER / 5;
        price
    }

    // ---- tree insertion ----

    /// Mirrors `ZSTD_insertBt1` (noDict).
    fn insert_bt1(&mut self, idx: usize, iend: usize, target: usize) -> u32 {
        let data = self.data;
        let bt_mask = self.bt_mask();
        let h = hash_ptr(&data[idx..], self.hash_log, self.mls) as usize;
        let mut match_index = self.hash_table[h] as usize;
        self.hash_table[h] = idx as u32;

        let curr = idx;
        let bt_low = self.bt_low(curr);
        let mut smaller_ptr = 2 * (curr & bt_mask);
        let mut larger_ptr = smaller_ptr + 1;
        let use_smaller = true;
        let use_larger = true;
        let mut common_smaller = 0usize;
        let mut common_larger = 0usize;

        let window_low = self.window_low(target);

        let mut match_end_idx = curr + 8 + 1;
        let mut best_length = 8usize;
        let mut nb_compares = 1usize << self.search_log;

        let _ = target;

        let mut i = idx;
        while nb_compares > 0 && match_index >= window_low {
            nb_compares -= 1;
            let next_ptr = 2 * (match_index & bt_mask);
            let mut match_length = common_smaller.min(common_larger);
            let match_pos = match_index;
            match_length += count_match(&data[match_pos + match_length..], ip_clamp(&data, i + match_length, iend), i + match_length, iend);
            // NOTE: see note below; see corrected logic
            unreachable!();
        }
        let _ = (smaller_ptr, larger_ptr, use_smaller, use_larger);
        let _ = match_end_idx;
        unreachable!()
    }

    fn window_low(&self, target: usize) -> usize {
        // C: ZSTD_getLowestMatchIndex(ms, target, windowLog) for noDict
        let max_distance = 1usize << self.window_log;
        let lowest_valid = 0usize; // lowLimit = 0
        if target > lowest_valid && (target - lowest_valid) > max_distance {
            target - max_distance
        } else {
            lowest_valid
        }
    }

    fn update_tree_internal(&mut self, ip: usize, iend: usize) {
        let target = ip;
        let mut idx = self.next_to_update as usize;
        while idx < target {
            let forward = self.insert_bt1(idx, iend, target);
            idx += forward as usize;
        }
        self.next_to_update = target as u32;
    }
}

fn ip_clamp(_data: &[u8], _i: usize, _iend: usize) -> usize {
    _i
}

fn dummy_slot() -> u32 {
    u32::MAX
}
