//! `BtOpt` price model — faithful port of the C reference `ZSTD_setBasePrices`,
//! `ZSTD_getMatchPrice`, `ZSTD_downscaleStats`/`ZSTD_scaleStats`,
//! `ZSTD_freqFromBitCost`, `ZSTD_rescaleFreqs` (noDict path) and the
//! `optStatePtr->priceTable` stretch DP over matches + literals
//! (`zstd-rs/zstd-safe/zstd-sys/zstd/lib/compress/zstd_opt.c`, noDict only;
//! dictionary-seeded entropy tables are NOT ported — see the module docs note
//! at the end).
//!
//! Mirrors the C reference `ZSTD_optimal_t` priceTable entries: each
//! stretch is "a match followed by N literals" and stores `price`, `off`
//! (offBase), `mlen` (match length of the match ending this stretch),
//! `litlen` (literals since the previous match), and `rep` (offset
//! history). The repcode history is NOT updated here — repcodes and the
//! rep-history-dependent price updates belong to 3.1.8.7c. `rep` is kept
//! for the layout but starts at `[1, 4, 8]` (`repStartValue`) and is never
//! written by this module.
//!
//! What is NOT ported (3.1.8.7c+): `ZSTD_newRep` / repcode updates,
//! `ZSTD_optLdm_*` LDM helpers, `_shortestPath` rewrite of the price table
//! into sequences, and dispatch. Large-match immediate-encoding and the
//! `with1literal` match+1-literal improvement are also out of scope.

use crate::common::{REP_START, RepStartType, highbit32};
use crate::decompress::sequences::{LL_BITS, ML_BITS};

use crate::compress::sequences::{llcode, mlcode};

/// Mirrors `ZSTD_OPT_NUM` (1 << 12).
pub(crate) const ZSTD_OPT_NUM: usize = 1 << 12;

/// Mirrors `ZSTD_OPT_SIZE`.
const OPT_SIZE: usize = ZSTD_OPT_NUM + 3;

const MAX_LIT: usize = 255;
const MAX_LL: usize = 35;
const MAX_ML: usize = 52;
const MAX_OFF: usize = 31;

const BLOCKSIZE_MAX: u32 = 1 << 17; // 128 KiB
const MINMATCH: u32 = 3;
const BITCOST_MULTIPLIER: u32 = 1 << 8;
const ZSTD_MAX_PRICE: i32 = 1 << 30;
const PREDEF_THRESHOLD: usize = 8;

/// Mirrors `ZSTD_bitWeight` (opt == 0 -> approximate bit accuracy).
const fn bit_weight(stat: u32) -> u32 {
    highbit32(stat + 1) * BITCOST_MULTIPLIER
}

/// Mirrors `ZSTD_fracWeight` (opt != 0 -> fractional bit accuracy).
const fn frac_weight(raw_stat: u32) -> u32 {
    let stat = raw_stat + 1;
    let hb = highbit32(stat);
    let b_weight = hb * BITCOST_MULTIPLIER;
    let f_weight = (stat << 8) >> hb;
    b_weight + f_weight
}

/// Mirrors `WEIGHT(stat, opt)`: opt == 0 -> bitWeight, opt != 0 -> fracWeight.
const fn weight(stat: u32, opt_level: i32) -> u32 {
    if opt_level != 0 {
        frac_weight(stat)
    } else {
        bit_weight(stat)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriceType {
    Dynamic,
    Predef,
}

/// Entropy statistics / price state. Mirrors C `optState_t` (noDict only;
/// the dictionary `symbolCosts` path is not ported).
#[derive(Debug, Clone)]
pub(crate) struct OptPriceState {
    price_type: PriceType,
    compressed_literals: bool,
    lit_freq: [u32; MAX_LIT + 1],
    lit_sum: u32,
    lit_length_freq: [u32; MAX_LL + 1],
    lit_length_sum: u32,
    match_length_freq: [u32; MAX_ML + 1],
    match_length_sum: u32,
    off_code_freq: [u32; MAX_OFF + 1],
    off_code_sum: u32,
    lit_sum_base_price: u32,
    lit_length_sum_base_price: u32,
    match_length_sum_base_price: u32,
    off_code_sum_base_price: u32,
}

/// Mirrors `ZSTD_downscaleStats` (`base_0possible` -> base
/// `(table[s] > 0)`, `base_1guaranteed` -> base = 1).
fn downscale_stats(table: &mut [u32], last_elt_index: usize, shift: u32, base1: bool) -> u32 {
    let mut sum = 0u32;
    for entry in table.iter_mut().take(last_elt_index + 1) {
        let base = u32::from(*entry > 0 || base1);
        let new_stat = base + (*entry >> shift);
        sum += new_stat;
        *entry = new_stat;
    }
    sum
}

fn sum_u32(table: &[u32]) -> u32 {
    table.iter().copied().sum()
}

/// Mirrors `ZSTD_scaleStats`.
fn scale_stats(table: &mut [u32], last_elt_index: usize, log_target: u32) -> u32 {
    let prev_sum = table[..=last_elt_index].iter().copied().sum();
    let factor = prev_sum >> log_target;
    if factor <= 1 {
        return prev_sum;
    }
    downscale_stats(
        &mut table[..=last_elt_index],
        last_elt_index,
        highbit32(factor),
        true,
    )
}

/// Mirrors `ZSTD_freqFromBitCost`.
#[cfg(test)]
const fn freq_from_bit_cost(bit_cost: u32, scale_log: u32) -> u32 {
    if bit_cost > 0 && bit_cost < scale_log {
        1u32 << (scale_log - bit_cost)
    } else {
        1
    }
}

const BASE_LL_FREQS: [u32; MAX_LL + 1] = {
    let mut t = [1u32; MAX_LL + 1];
    t[0] = 4;
    t[1] = 2;
    t
};

const BASE_OFC_FREQS: [u32; MAX_OFF + 1] = {
    let mut t = [1u32; MAX_OFF + 1];
    t[0] = 6;
    t[1] = 2;
    t[4] = 2;
    t[5] = 3;
    t[6] = 4;
    t[7] = 4;
    t[8] = 4;
    t[9] = 3;
    t[10] = 2;
    t
};

/// Mirrors `HIST_count_simple` (noDict): zeroes the histogram and counts
/// literals.
fn count_literals(lit_freq: &mut [u32; MAX_LIT + 1], src: &[u8]) {
    for v in lit_freq.iter_mut() {
        *v = 0;
    }
    for &b in src {
        lit_freq[b as usize] += 1;
    }
}

impl OptPriceState {
    pub(crate) const fn new(compressed_literals: bool) -> Self {
        Self {
            price_type: PriceType::Dynamic,
            compressed_literals,
            lit_freq: [0; MAX_LIT + 1],
            lit_sum: 0,
            lit_length_freq: [0; MAX_LL + 1],
            lit_length_sum: 0,
            match_length_freq: [0; MAX_ML + 1],
            match_length_sum: 0,
            off_code_freq: [0; MAX_OFF + 1],
            off_code_sum: 0,
            lit_sum_base_price: 0,
            lit_length_sum_base_price: 0,
            match_length_sum_base_price: 0,
            off_code_sum_base_price: 0,
        }
    }

    /// First-block detection (mirrors `ZSTD_rescaleFreqs`): entropy stats
    /// have not been accumulated yet.
    pub(crate) const fn is_fresh(&self) -> bool {
        self.lit_length_sum == 0
    }

    #[cfg(test)]
    pub(crate) const fn price_type(&self) -> PriceType {
        self.price_type
    }

    /// Mirrors `ZSTD_setBasePrices`.
    pub(crate) const fn set_base_prices(&mut self, opt_level: i32) {
        if self.compressed_literals {
            self.lit_sum_base_price = weight(self.lit_sum, opt_level);
        }
        self.lit_length_sum_base_price = weight(self.lit_length_sum, opt_level);
        self.match_length_sum_base_price = weight(self.match_length_sum, opt_level);
        self.off_code_sum_base_price = weight(self.off_code_sum, opt_level);
    }

    /// Mirrors `ZSTD_updateStats` (noDict): counts the literals of one
    /// stored sequence plus the literal/match-length / offset-code codes.
    pub(crate) fn add_sequence_stats(
        &mut self,
        literals: &[u8],
        lit_length: u32,
        off_base: u32,
        match_length: u32,
    ) {
        if self.compressed_literals {
            for &b in literals.iter().take(lit_length as usize) {
                self.lit_freq[b as usize] += 2;
            }
            self.lit_sum += lit_length * 2;
        }
        let ll_code = llcode(lit_length) as usize;
        self.lit_length_freq[ll_code] += 1;
        self.lit_length_sum += 1;
        let off_code = highbit32(off_base) as usize;
        self.off_code_freq[off_code] += 1;
        self.off_code_sum += 1;
        let ml_base = match_length - MINMATCH;
        let ml_code = mlcode(ml_base) as usize;
        self.match_length_freq[ml_code] += 1;
        self.match_length_sum += 1;
    }

    /// Mirrors the noDict branch of `ZSTD_rescaleFreqs`. First block (when
    /// `lit_length_sum == 0`): inits entropy stats from the source (literals)
    /// plus baseline sequence tables. Subsequent blocks: scale down
    /// accumulated stats. Computes base prices at the end.
    pub(crate) fn rescale_freqs(&mut self, src: &[u8], opt_level: i32) {
        self.price_type = PriceType::Dynamic;

        if self.lit_length_sum == 0 {
            if src.len() <= PREDEF_THRESHOLD {
                self.price_type = PriceType::Predef;
            }

            if self.compressed_literals {
                count_literals(&mut self.lit_freq, src);
                self.lit_sum = downscale_stats(&mut self.lit_freq, MAX_LIT, 8, false);
            }

            self.lit_length_freq = BASE_LL_FREQS;
            self.lit_length_sum = sum_u32(&self.lit_length_freq);

            self.match_length_freq = [1; MAX_ML + 1];
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions and lens are < 2^24 (128 KiB blocks)"
            )]
            {
                self.match_length_sum = (MAX_ML + 1) as u32;
            }

            self.off_code_freq = BASE_OFC_FREQS;
            self.off_code_sum = sum_u32(&self.off_code_freq);
        } else {
            if self.compressed_literals {
                self.lit_sum = scale_stats(&mut self.lit_freq, MAX_LIT, 12);
            }
            self.lit_length_sum = scale_stats(&mut self.lit_length_freq, MAX_LL, 11);
            self.match_length_sum = scale_stats(&mut self.match_length_freq, MAX_ML, 11);
            self.off_code_sum = scale_stats(&mut self.off_code_freq, MAX_OFF, 11);
        }

        self.set_base_prices(opt_level);
    }

    /// Mirrors `ZSTD_rawLiteralsCost`.
    pub(crate) fn raw_literals_cost(
        &self,
        literals: &[u8],
        lit_length: u32,
        opt_level: i32,
    ) -> u32 {
        if lit_length == 0 {
            return 0;
        }
        if !self.compressed_literals {
            return lit_length * 8 * BITCOST_MULTIPLIER;
        }
        if self.price_type == PriceType::Predef {
            return (lit_length * 6) * BITCOST_MULTIPLIER;
        }
        let mut price = self.lit_sum_base_price * lit_length;
        let lit_price_max = self.lit_sum_base_price - BITCOST_MULTIPLIER;
        for &lit in literals.iter().take(lit_length as usize) {
            let mut lit_price = weight(self.lit_freq[lit as usize], opt_level);
            if lit_price > lit_price_max {
                lit_price = lit_price_max;
            }
            price -= lit_price;
        }
        price
    }

    /// Mirrors `ZSTD_litLengthPrice`.
    pub(crate) fn lit_length_price(&self, lit_length: u32, opt_level: i32) -> u32 {
        if self.price_type == PriceType::Predef {
            return weight(lit_length, opt_level);
        }
        if lit_length == BLOCKSIZE_MAX {
            return BITCOST_MULTIPLIER + self.lit_length_price_at(BLOCKSIZE_MAX - 1, opt_level);
        }
        self.lit_length_price_at(lit_length, opt_level)
    }

    /// Helper for the `BLOCKSIZE_MAX` self-reference (no recursion at runtime).
    fn lit_length_price_at(&self, lit_length: u32, opt_level: i32) -> u32 {
        let ll_code = llcode(lit_length) as usize;
        (u32::from(LL_BITS[ll_code]) * BITCOST_MULTIPLIER) + self.lit_length_sum_base_price
            - weight(self.lit_length_freq[ll_code], opt_level)
    }

    /// Mirrors `ZSTD_getMatchPrice`.
    pub(crate) fn get_match_price(&self, off_base: u32, match_length: u32, opt_level: i32) -> u32 {
        debug_assert!(match_length >= MINMATCH);
        let off_code = highbit32(off_base);
        let ml_base = match_length - MINMATCH;

        if self.price_type == PriceType::Predef {
            return weight(ml_base, opt_level) + (16 + off_code) * BITCOST_MULTIPLIER;
        }

        let mut price = (off_code * BITCOST_MULTIPLIER)
            + (self.off_code_sum_base_price
                - weight(self.off_code_freq[off_code as usize], opt_level));
        if opt_level < 2 && off_code >= 20 {
            price += (off_code - 19) * 2 * BITCOST_MULTIPLIER;
        }

        let ml_code = mlcode(ml_base) as usize;
        price += (u32::from(ML_BITS[ml_code]) * BITCOST_MULTIPLIER)
            + (self.match_length_sum_base_price
                - weight(self.match_length_freq[ml_code], opt_level));

        price += BITCOST_MULTIPLIER / 5;
        price
    }
}

/// A match found by the finder: `off` is an offBase and `len` in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Match {
    pub off: u32,
    pub len: u32,
}

/// Mirrors C `ZSTD_optimal_t`. `rep` is kept for layout but never written
/// in this module (repcodes are 3.1.8.7c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stretch {
    pub price: i32,
    pub off: u32,
    pub mlen: u32,
    pub litlen: u32,
    pub rep: RepStartType,
}

/// Mirrors `optStatePtr->priceTable` (`ZSTD_OPT_SIZE` entries; index = position
/// within the segment). Backed by a caller-supplied scratch buffer (reused
/// across blocks) rather than an owned `Vec`.
#[derive(Debug)]
pub(crate) struct PriceTable<'a> {
    stretches: &'a mut Vec<Stretch>,
}

impl<'a> PriceTable<'a> {
    /// Reinitializes the buffer to `OPT_SIZE` stretches (capacity retained).
    pub(crate) fn new(stretches: &'a mut Vec<Stretch>) -> Self {
        stretches.clear();
        stretches.resize(
            OPT_SIZE,
            Stretch {
                price: 0,
                off: 0,
                mlen: 0,
                litlen: 0,
                rep: REP_START,
            },
        );
        Self { stretches }
    }

    pub(crate) fn stretch(&self, pos: usize) -> &Stretch {
        &self.stretches[pos]
    }

    pub(crate) fn stretch_mut(&mut self, pos: usize) -> &mut Stretch {
        &mut self.stretches[pos]
    }

    /// Mirrors the `opt[0]` init + minMatch fill of the forward pass.
    /// `litlen` is the literal run length before the first match. The
    /// `last_pos` is computed from the matches in `set_initial_match_prices`.
    /// `rep` is the offset history of the stretch (set on `stretches[0]`).
    pub(crate) fn init_first_stretch(
        &mut self,
        litlen: u32,
        state: &OptPriceState,
        opt_level: i32,
        min_match: u32,
        rep: RepStartType,
    ) {
        let s = &mut self.stretches[0];
        s.mlen = 0;
        s.litlen = litlen;
        s.price = state.lit_length_price(litlen, opt_level).cast_signed();
        s.rep = rep;

        for (pos, s) in self
            .stretches
            .iter_mut()
            .enumerate()
            .take(min_match as usize)
            .skip(1)
        {
            s.price = ZSTD_MAX_PRICE;
            s.mlen = 0;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions and lens are < 2^24 (128 KiB blocks)"
            )]
            {
                s.litlen = litlen + pos as u32;
            }
        }
    }

    /// Mirrors the "set prices for first matches starting position == 0"
    /// block: for each match, every pos in `min_match..=end` gets a price.
    /// Returns the `last_pos` (= max match end, or `min_match - 1` if no
    /// matches) and leaves `stretches[last_pos + 1].price = ZSTD_MAX_PRICE`.
    pub(crate) fn set_initial_match_prices(
        &mut self,
        matches: &[Match],
        min_match: u32,
        state: &OptPriceState,
        opt_level: i32,
    ) -> u32 {
        let mut pos = min_match as usize;
        for &m in matches {
            let end = m.len as usize;
            while pos <= end && pos < OPT_SIZE {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                let match_price = state.get_match_price(m.off, pos as u32, opt_level);
                let sequence_price = self.stretches[0].price + match_price.cast_signed();
                let s = &mut self.stretches[pos];
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "block positions and lens are < 2^24 (128 KiB blocks)"
                )]
                {
                    s.mlen = pos as u32;
                }
                s.off = m.off;
                s.litlen = 0;
                s.price = sequence_price + state.lit_length_price(0, opt_level).cast_signed();
                pos += 1;
            }
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        if pos > 0 && pos < OPT_SIZE {
            let last_pos = pos - 1;
            self.stretches[pos].price = ZSTD_MAX_PRICE;
            last_pos as u32
        } else {
            // pos 0 impossible (min_match >= 3)
            min_match.saturating_sub(1)
        }
    }

    /// Mirrors the "Fix current position with one literal if cheaper" block
    /// (WITHOUT the repcode history update / `with1literal` improvement —
    /// those are 3.1.8.7c). Returns `Some(prevMatch)` (the stretch at `cur`
    /// before the update) if the literal improved the price at `cur`.
    pub(crate) fn literal_step(
        &mut self,
        cur: usize,
        literal: u8,
        state: &OptPriceState,
        opt_level: i32,
    ) -> Option<Stretch> {
        let lit_len = self.stretches[cur - 1].litlen + 1;
        let price = self.stretches[cur - 1].price
            + literal_price(literal, state, opt_level).cast_signed()
            + ll_inc_price(lit_len, state, opt_level);
        if price <= self.stretches[cur].price {
            let prev_match = self.stretches[cur];
            self.stretches[cur] = self.stretches[cur - 1];
            self.stretches[cur].litlen = lit_len;
            self.stretches[cur].price = price;
            Some(prev_match)
        } else {
            None
        }
    }

    /// Mirrors the "set prices using matches found at position == cur" block.
    /// `cur` is the position in the priceTable (data-relative); matches are
    /// those found at `ip + cur`. Returns the updated `last_pos`.
    pub(crate) fn set_match_prices(
        &mut self,
        cur: usize,
        matches: &[Match],
        min_match: u32,
        state: &OptPriceState,
        opt_level: i32,
        last_pos: u32,
    ) -> u32 {
        let base_price =
            self.stretches[cur].price + state.lit_length_price(0, opt_level).cast_signed();
        let mut last_pos = last_pos as usize;
        for (match_nb, &m) in matches.iter().enumerate() {
            let offset = m.off;
            let last_ml = m.len;
            let start_ml = if match_nb > 0 {
                matches[match_nb - 1].len + 1
            } else {
                min_match
            };
            let mut mlen = last_ml;
            while mlen >= start_ml {
                let pos = cur + mlen as usize;
                if pos >= OPT_SIZE {
                    break;
                }
                let price =
                    base_price + state.get_match_price(offset, mlen, opt_level).cast_signed();
                if (pos > last_pos) || (price < self.stretches[pos].price) {
                    while last_pos < pos {
                        last_pos += 1;
                        self.stretches[last_pos].price = ZSTD_MAX_PRICE;
                        self.stretches[last_pos].litlen = 1;
                    }
                    let s = &mut self.stretches[pos];
                    s.mlen = mlen;
                    s.off = offset;
                    s.litlen = 0;
                    s.price = price;
                } else if opt_level == 0 {
                    break;
                }
                mlen = mlen.saturating_sub(1);
            }
        }
        if last_pos < OPT_SIZE - 1 {
            self.stretches[last_pos + 1].price = ZSTD_MAX_PRICE;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        {
            last_pos as u32
        }
    }
}

/// Mirrors `LIT_PRICE`.
pub(crate) fn literal_price(byte: u8, state: &OptPriceState, opt_level: i32) -> u32 {
    state.raw_literals_cost(&[byte], 1, opt_level)
}

/// Mirrors `LL_PRICE(l)` (same as `ZSTD_litLengthPrice`).
pub(crate) fn ll_price(lit_len: u32, state: &OptPriceState, opt_level: i32) -> u32 {
    state.lit_length_price(lit_len, opt_level)
}

/// Mirrors `LL_INCPRICE(l)` (`LL_PRICE(l) - LL_PRICE(l-1)`).
pub(crate) fn ll_inc_price(lit_len: u32, state: &OptPriceState, opt_level: i32) -> i32 {
    ll_price(lit_len, state, opt_level).cast_signed()
        - ll_price(lit_len.saturating_sub(1), state, opt_level).cast_signed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dynamic_state(src: &[u8], opt_level: i32) -> OptPriceState {
        let mut s = OptPriceState::new(true);
        s.rescale_freqs(src, opt_level);
        s
    }

    #[test]
    fn weights_match_hand_computed() {
        assert_eq!(bit_weight(0), 0); // highbit32(1) = 0
        assert_eq!(bit_weight(1), 256); // highbit32(2) = 1
        assert_eq!(bit_weight(2), 256); // highbit32(3) = 1
        assert_eq!(bit_weight(3), 512); // highbit32(4) = 2
        assert_eq!(bit_weight(255), 2048); // highbit32(256) = 8
        assert_eq!(frac_weight(0), 256); // stat=1: B=0, F=256
        assert_eq!(frac_weight(1), 512); // stat=2: B=256, F=256
        assert_eq!(frac_weight(7), 1024); // stat=8: B=768, F=256
        assert_eq!(frac_weight(255), 2304); // stat=256: B=2048, F=256
    }

    #[test]
    fn scale_and_downscale_stats() {
        // base_0possible: base = (table[s] > 0)
        let mut t = [2u32];
        let sum = downscale_stats(&mut t, 0, 1, false);
        assert_eq!(sum, 2); // base=1 (nonzero), new = 1 + (2>>1) = 2
        assert_eq!(t[0], 2);

        // base_1guaranteed: base = 1
        let mut t = [0u32];
        let sum = downscale_stats(&mut t, 0, 1, true);
        assert_eq!(sum, 1); // base=1, new = 1 + 0 = 1

        // scale_stats: factor <= 1 -> unchanged sum
        let mut t = [10u32];
        let sum = scale_stats(&mut t, 0, 4);
        assert_eq!(sum, 10); // 10 >> 4 = 0 -> return prevsum

        // scale_stats: factor = 6 -> downscale by highbit32(6)=2, guaranteed base
        let mut t = [100u32];
        let sum = scale_stats(&mut t, 0, 4);
        assert_eq!(sum, 26); // base=1, new = 1 + (100>>2) = 26
        assert_eq!(t[0], 26);
    }

    #[test]
    fn freq_from_bit_cost_boundaries() {
        assert_eq!(freq_from_bit_cost(0, 11), 1);
        assert_eq!(freq_from_bit_cost(2, 11), 1 << 9);
        assert_eq!(freq_from_bit_cost(11, 11), 1);
        assert_eq!(freq_from_bit_cost(12, 11), 1);
    }

    #[test]
    fn base_tables_known_sums() {
        // noDict baseline tables
        assert_eq!(sum_u32(&BASE_LL_FREQS), 40); // 4 + 2 + 34*1
        assert_eq!(sum_u32(&BASE_OFC_FREQS), 53);
        assert_eq!(BASE_OFC_FREQS[0], 6);
        assert_eq!(BASE_LL_FREQS[0], 4);
        assert_eq!(BASE_LL_FREQS[1], 2);
        assert_eq!(BASE_LL_FREQS[2], 1);
        assert_eq!(BASE_OFC_FREQS[10], 2);
        assert_eq!(BASE_OFC_FREQS[11], 1);
    }

    #[test]
    fn first_block_seeding_is_dynamic_and_hand_computed() {
        // 9 bytes, all 0x61: srcSize = 9 > 8 -> dynamic (not predef)
        let src = [0x61u8; 9];
        let s = dynamic_state(&src, 0);
        assert_eq!(s.price_type(), PriceType::Dynamic);
        assert_eq!(s.lit_freq[0x61], 1); // 1 + (9>>8)
        assert_eq!(s.lit_sum, 1);
        assert_eq!(s.lit_length_sum, 40);
        assert_eq!(s.match_length_sum, 53);
        assert_eq!(s.off_code_sum, 53);
        // base prices (optLevel = 0 -> bitWeight)
        assert_eq!(s.lit_sum_base_price, bit_weight(1)); // 256
        assert_eq!(s.lit_length_sum_base_price, bit_weight(40)); // 1280
        assert_eq!(s.match_length_sum_base_price, bit_weight(53)); // 1280
        assert_eq!(s.off_code_sum_base_price, bit_weight(53)); // 1280
    }

    #[test]
    fn predef_price_type_for_small_src() {
        let src = [0x61u8; 8];
        let s = dynamic_state(&src, 0);
        assert_eq!(s.price_type(), PriceType::Predef);
    }

    #[test]
    fn match_price_hand_computed() {
        let src = [0x61u8; 9];
        let s = dynamic_state(&src, 0); // optLevel = 0 -> bitWeight, dynamic
        let price = s.get_match_price(10, 5, 0);
        // hand-computed: offCode=3, mlCode(2)=2
        // price = 3*256 + (1280 - 256) + 0*256 + (1280 - 256) + 51 = 2867
        assert_eq!(price, 2867);
    }

    #[test]
    fn match_price_predef_hand_computed() {
        let src = [0x61u8; 8]; // <= 8 -> predef
        let s = dynamic_state(&src, 0);
        let price = s.get_match_price(10, 5, 0);
        // predef: WEIGHT(mlBase=2) + (16 + offCode=3) * 256
        // bitWeight(2) = 256; (19)*256 = 4864; total = 5120
        assert_eq!(price, 5120);
    }

    #[test]
    fn lit_length_price_hand_computed() {
        let src = [0x61u8; 9];
        let s = dynamic_state(&src, 0);
        // litLengthPrice(0): ll_code(0)=0, LL_BITS[0]=0
        // price = 0 + 1280 - bit_weight(baseLLfreqs[0]=4)
        // bit_weight(4) = highbit32(5)*256 = 2*256 = 512 -> 768
        assert_eq!(s.lit_length_price(0, 0), 768);
        // litLengthPrice(1): ll_code(1)=1, LL_BITS[1]=0
        // price = 0 + 1280 - bit_weight(baseLLfreqs[1]=2)
        // bit_weight(2) = 256 -> 1024
        assert_eq!(s.lit_length_price(1, 0), 1024);
        // LL_INCPRICE(1) = 1024 - 768 = 256
        assert_eq!(ll_inc_price(1, &s, 0), 256);
    }

    #[test]
    fn raw_literals_cost_hand_computed() {
        let src = [0x61u8; 9];
        let s = dynamic_state(&src, 0);
        // one literal 0x61: price = litSumBasePrice*1 - cap(WEIGHT(1) > 0 -> 0)
        // litSumBasePrice = bit_weight(1) = 256; litPriceMax = 0
        // litPrice = 256 > 0 -> capped to 0; price = 256
        assert_eq!(s.raw_literals_cost(&[0x61], 1, 0), 256);
    }

    #[test]
    fn price_table_initial_match_prices() {
        let src = [0x61u8; 12];
        let s = dynamic_state(&src, 0);
        let min_match = 5u32;
        let mut stretches = Vec::new();
        let mut table = PriceTable::new(&mut stretches);
        table.init_first_stretch(0, &s, 0, min_match, REP_START);
        let matches = [Match { off: 10, len: 5 }, Match { off: 12, len: 6 }];
        let last_pos = table.set_initial_match_prices(&matches, min_match, &s, 0);
        // opt[0].price = LL_PRICE(0) = 768
        assert_eq!(table.stretch(0).price, 768);
        assert_eq!(table.stretch(0).mlen, 0);
        assert_eq!(table.stretch(0).litlen, 0);
        // match 1 (off=10): pos in 5..=5 -> price = 768 + matchPrice(10,5) + LL_PRICE(0)
        let mp = s.get_match_price(10, 5, 0).cast_signed();
        assert_eq!(table.stretch(5).mlen, 5);
        assert_eq!(table.stretch(5).off, 10);
        assert_eq!(table.stretch(5).litlen, 0);
        assert_eq!(table.stretch(5).price, 768 + mp + 768);
        // match 2 (off=12): pos 6 (continues from pos=6 after match 1)
        let mp2 = s.get_match_price(12, 6, 0).cast_signed();
        assert_eq!(table.stretch(6).mlen, 6);
        assert_eq!(table.stretch(6).price, 768 + mp2 + 768);
        assert_eq!(last_pos, 6);
        // pos 7 initialized to MAX_PRICE
        assert_eq!(table.stretch(7).price, ZSTD_MAX_PRICE);
    }

    #[test]
    fn set_match_prices_hand_computed() {
        let src = [0x61u8; 12];
        let s = dynamic_state(&src, 0); // optLevel = 0
        let mut stretches = Vec::new();
        let mut table = PriceTable::new(&mut stretches);
        table.stretch_mut(0).price = 3000;
        table.stretch_mut(0).mlen = 0;
        table.stretch_mut(0).litlen = 0;
        let matches = [Match { off: 10, len: 5 }, Match { off: 12, len: 6 }];
        let last_pos = table.set_match_prices(0, &matches, 5, &s, 0, 0);
        let base = 3000 + s.lit_length_price(0, 0).cast_signed();
        let mp = s.get_match_price(10, 5, 0).cast_signed();
        let mp2 = s.get_match_price(12, 6, 0).cast_signed();
        assert_eq!(table.stretch(5).mlen, 5);
        assert_eq!(table.stretch(5).off, 10);
        assert_eq!(table.stretch(5).litlen, 0);
        assert_eq!(table.stretch(5).price, base + mp);
        assert_eq!(table.stretch(6).mlen, 6);
        assert_eq!(table.stretch(6).price, base + mp2);
        assert_eq!(last_pos, 6);
        assert_eq!(table.stretch(7).price, ZSTD_MAX_PRICE);
    }

    #[test]
    fn literal_step_improves_price() {
        let src = [0x61u8; 12];
        let s = dynamic_state(&src, 0);
        let mut stretches = Vec::new();
        let mut table = PriceTable::new(&mut stretches);
        table.init_first_stretch(0, &s, 0, 5, REP_START);
        table.stretch_mut(3).price = 4000;
        table.stretch_mut(3).litlen = 0;
        table.stretch_mut(3).mlen = 0;
        // now a literal at pos 4: price = 4000 + lit_price(0x61) + ll_inc_price(1)
        let improved = table.literal_step(4, 0x61, &s, 0);
        assert!(improved.is_some());
        // recompute: price(3)=4000; litlen(4) = litlen(3)+1 = 1; price = 4000 + 256 + 256
        assert_eq!(table.stretch(4).price, 4000 + 256 + 256);
        assert_eq!(table.stretch(4).litlen, 1);
        // the replacement leaves mlen/off inherited from the previous stretch
        assert_eq!(table.stretch(4).mlen, 0);
    }
    #[test]
    fn raw_literals_cost_zero_literals_length() {
        let s = dynamic_state(&[0x61u8; 9], 0);
        assert_eq!(s.raw_literals_cost(&[0x61], 0, 0), 0);
    }

    #[test]
    fn raw_literals_cost_uncompressed_literals() {
        let s = OptPriceState::new(false);
        assert_eq!(
            s.raw_literals_cost(&[0x61, 0x62], 3, 0),
            3 * 8 * BITCOST_MULTIPLIER
        );
    }

    #[test]
    fn raw_literals_cost_predef_price_type() {
        let mut s = OptPriceState::new(true);
        s.price_type = PriceType::Predef;
        assert_eq!(
            s.raw_literals_cost(&[0x61, 0x62, 0x63], 2, 0),
            2 * 6 * BITCOST_MULTIPLIER
        );
    }

    #[test]
    fn raw_literals_cost_unclamped_branch() {
        let mut s = OptPriceState::new(true);
        s.price_type = PriceType::Dynamic;
        s.lit_sum_base_price = 1000;
        s.lit_freq[0x61] = 1;
        // no clamping: weight(1, 0) = 256 <= lit_price_max = 744
        assert_eq!(s.raw_literals_cost(&[0x61], 1, 0), 1000 - 256);
        // lit_length exceeds provided literals: loop bound is the literal count
        assert_eq!(s.raw_literals_cost(&[0x61], 3, 0), 3000 - 256);
    }

    #[test]
    fn raw_literals_cost_clamped_branch() {
        let mut s = OptPriceState::new(true);
        s.price_type = PriceType::Dynamic;
        s.lit_sum_base_price = 300;
        s.lit_freq[0x61] = 255;
        // weight(255, 0) > lit_price_max = 44 -> clamped to 44
        assert_eq!(s.raw_literals_cost(&[0x61], 2, 0), 600 - 44);
    }
}
