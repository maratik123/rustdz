//! Training statistics: `TrainingStats` accumulators over training samples.

use crate::compress::block::match_finding::longest_match;
use crate::compress::hash_table::{HashTable, hash_ptr};
use crate::compress::histogram::histogram;
use crate::compress::params::MinMatch::MinMatch4;
use crate::compress::sequences::{llcode, mlcode, ofcode};

// --- Training statistics (Phase 4.1.3.1) ---

pub(crate) const MAX_LL: usize = 35;
pub(crate) const MAX_ML: usize = 52;
pub(crate) const MAX_OFFCODE: usize = 30;
const MAX_REPOFFSET: usize = 1024;
const REP_NUM: u32 = 3;
const MIN_MATCH: usize = 3;
const TRAIN_WINDOW_LOG: u8 = 21;

/// Statistics gathered over a set of training samples, mirroring the C
/// `ZDICT_countEStats` accumulators. Not public — consumed by 4.1.3.2.
// offcodeMax is not known yet (no dictBufferSize), so counts are kept raw;
// 4.1.3.2 will truncate to highbit32(dictBufferSize + 128KB).
#[derive(Debug, Clone)]
pub(crate) struct TrainingStats {
    pub(crate) count_lit: [u32; 256],
    pub(crate) offcode_count: [u32; MAX_OFFCODE + 1],
    pub(crate) match_length_count: [u32; MAX_ML + 1],
    pub(crate) lit_length_count: [u32; MAX_LL + 1],
    pub(crate) rep_offset: [u32; MAX_REPOFFSET],
}

impl Default for TrainingStats {
    fn default() -> Self {
        let mut rep_offset = [0u32; MAX_REPOFFSET];
        rep_offset[1] = 1;
        rep_offset[4] = 1;
        rep_offset[8] = 1;
        Self {
            count_lit: [1u32; 256],
            offcode_count: [1u32; MAX_OFFCODE + 1],
            match_length_count: [1u32; MAX_ML + 1],
            lit_length_count: [1u32; MAX_LL + 1],
            rep_offset,
        }
    }
}

impl TrainingStats {
    pub(crate) fn collect_sample(&mut self, data: &[u8]) {
        let window_size = 1usize << TRAIN_WINDOW_LOG;
        let mut table = HashTable::new(TRAIN_WINDOW_LOG);
        let mut pos = 0usize;
        let mut sequences: Vec<(u32, u32, u32)> = Vec::new(); // (ll, offBase, mlBase)
        let mut lit_start = 0usize;

        while pos < data.len() {
            let match_ = longest_match(
                data,
                &table,
                pos,
                window_size,
                MIN_MATCH,
                TRAIN_WINDOW_LOG,
                MinMatch4,
            );
            let h = hash_ptr(&data[pos..], TRAIN_WINDOW_LOG, MinMatch4);
            if let Ok(p) = u32::try_from(pos) {
                table.insert(h, p);
            }
            if let Some(m) = match_ {
                let ll = u32::try_from(pos - lit_start).unwrap_or(u32::MAX);
                let off_base = m.offset + REP_NUM;
                sequences.push((ll, off_base, m.length));
                let h = histogram(&data[lit_start..pos]);
                for (c, &ch) in self.count_lit.iter_mut().zip(h.iter()) {
                    *c += ch;
                }
                pos += m.length as usize;
                lit_start = pos;
            } else {
                pos += 1;
            }
        }

        // trailing literal run
        if lit_start < data.len() {
            let h = histogram(&data[lit_start..]);
            for (c, &ch) in self.count_lit.iter_mut().zip(h.iter()) {
                *c += ch;
            }
        }

        for &(ll, off_base, ml) in &sequences {
            let ll_c = usize::from(llcode(ll));
            if ll_c <= MAX_LL {
                self.lit_length_count[ll_c] += 1;
            }
            let ml_c = usize::from(mlcode(ml));
            if ml_c <= MAX_ML {
                self.match_length_count[ml_c] += 1;
            }
            let off_c = usize::from(ofcode(off_base));
            if off_c <= MAX_OFFCODE {
                self.offcode_count[off_c] += 1;
            }
        }

        if sequences.len() >= 2 {
            let max_rep = u32::try_from(MAX_REPOFFSET).unwrap_or(u32::MAX);
            let offset1 = sequences[0].1.saturating_sub(REP_NUM);
            let offset2 = sequences[1].1.saturating_sub(REP_NUM);
            let offset1 = if offset1 >= max_rep { 0 } else { offset1 };
            let offset2 = if offset2 >= max_rep { 0 } else { offset2 };
            self.rep_offset[usize::try_from(offset1).unwrap_or(0)] += 3;
            self.rep_offset[usize::try_from(offset2).unwrap_or(0)] += 1;
        }
    }

    pub(crate) fn collect_samples<'a>(&mut self, samples: impl Iterator<Item = &'a [u8]>) {
        for sample in samples {
            self.collect_sample(sample);
        }
    }

    #[cfg(test)]
    pub(crate) fn total_count(&self) -> u64 {
        self.count_lit.iter().map(|&c| u64::from(c)).sum::<u64>()
            + self
                .offcode_count
                .iter()
                .map(|&c| u64::from(c))
                .sum::<u64>()
    }

    #[cfg(test)]
    pub(crate) fn match_length_total(&self) -> u64 {
        self.match_length_count.iter().map(|&c| u64::from(c)).sum()
    }

    #[cfg(test)]
    pub(crate) fn lit_length_total(&self) -> u64 {
        self.lit_length_count.iter().map(|&c| u64::from(c)).sum()
    }
}
