//! Training statistics: `TrainingStats` accumulators over training samples,
//! plus `DictAwareStats` (C `ZDICT_countEStats`) which compresses each
//! sample against the dictionary content with the CDict-derived params.

use crate::common::RepHistory;
use crate::compress::block::match_finding::longest_match;
use crate::compress::block::{
    BlockPipelineCtx, DictFlags, DictMode, EncodeBodyCtx, FrameShared, MIN_PRESKIP_SIZE,
    build_sequences, encode_compressed_body, min_gain,
};
use crate::compress::consts::BLOCKSIZE_MAX;
use crate::compress::hash_table::{HashTable, hash_ptr};
use crate::compress::histogram::histogram;
use crate::compress::params::MinMatch::MinMatch4;
use crate::compress::params::{CParams, resolve_row_match_finder};
use crate::compress::sequences::{SeqStore, llcode, mlcode, ofcode, seq_to_codes};
use crate::compress::strategy::row::advance_hash_salt;
use crate::workspace::CompressWorkspace;

// --- Training statistics (Phase 4.1.3.1) ---

pub(crate) const MAX_LL: usize = 35;
pub(crate) const MAX_ML: usize = 52;
pub(crate) const MAX_OFFCODE: usize = 30;
const MAX_REPOFFSET: usize = 1024;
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
                let off_base = m.offset + RepHistory::LEN;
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
            let offset1 = sequences[0].1.saturating_sub(RepHistory::LEN);
            let offset2 = sequences[1].1.saturating_sub(RepHistory::LEN);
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

/// Dict-aware statistics (C `ZDICT_countEStats`): one fresh `compressBegin`
/// (attach-dict) + one capped `compressBlock` per sample against `content`,
/// accumulating the block's literals and `seqToCodes` codes. A block that
/// would be emitted raw (`cSize == 0`: pre-skip, declined, or min-gain)
/// contributes nothing, as in C.
#[derive(Debug, Clone, Default)]
pub(crate) struct DictAwareStats {
    pub(crate) stats: TrainingStats,
}

impl DictAwareStats {
    pub(crate) fn collect_samples(
        &mut self,
        content: &[u8],
        samples: &[&[u8]],
        base_params: CParams,
        cdict_params: CParams,
        workspace: &mut CompressWorkspace,
    ) {
        for sample in samples {
            self.collect_sample(content, sample, base_params, cdict_params, workspace);
        }
    }

    fn init_shared(
        content: &[u8],
        params: CParams,
        workspace: &mut CompressWorkspace,
    ) -> FrameShared {
        let dict_row_matchfinder =
            resolve_row_match_finder(None, params.strategy, u32::from(params.window_log.get()));
        let row_hash_salt = if dict_row_matchfinder {
            advance_hash_salt(workspace.row_hash_salt, workspace.row_hash_salt_entropy)
        } else {
            workspace.row_hash_salt
        };
        let shared = FrameShared {
            prefix_len: content.len(),
            dict_flags: DictFlags {
                dict_prefix: !content.is_empty(),
                dict_row_matchfinder,
                fill_ldm_dict: false,
            },
            dict_mode: DictMode::Attach,
            dict_params: Some(params),
            prev_rep: RepHistory::new(),
            ldm_rep: RepHistory::new(),
            row_rep: RepHistory::new(),
            column_rep: RepHistory::new(),
            ldm_next_to_update: content.len(),
            row_next_to_update: content.len(),
            column_next_to_update: content.len(),
            row_hash_salt,
            row_hash_salt_entropy: workspace.row_hash_salt_entropy,
            ..FrameShared::default()
        };
        // The `compressBegin` reset already advanced the row salt; persist
        // it before any early return, as a reused CCtx does.
        workspace.row_hash_salt = shared.row_hash_salt;
        workspace.row_hash_salt_entropy = shared.row_hash_salt_entropy;
        shared
    }

    fn accumulate(&mut self, shared: &FrameShared) {
        for &byte in &shared.matcher.literals_buf {
            self.stats.count_lit[usize::from(byte)] += 1;
        }
        let mut store = SeqStore::new();
        store.sequences.extend_from_slice(&shared.matcher.seqs);
        if seq_to_codes(&mut store).is_err() {
            return;
        }
        for &code in &store.of_code {
            if usize::from(code) <= MAX_OFFCODE {
                self.stats.offcode_count[usize::from(code)] += 1;
            }
        }
        for &code in &store.ml_code {
            if usize::from(code) <= MAX_ML {
                self.stats.match_length_count[usize::from(code)] += 1;
            }
        }
        for &code in &store.ll_code {
            if usize::from(code) <= MAX_LL {
                self.stats.lit_length_count[usize::from(code)] += 1;
            }
        }
        if store.sequences.len() >= 2 {
            let max_rep = u32::try_from(MAX_REPOFFSET).unwrap_or(u32::MAX);
            let clamp = |off_base: u32| {
                let offset = off_base.saturating_sub(RepHistory::LEN);
                if offset >= max_rep { 0 } else { offset }
            };
            self.stats.rep_offset
                [usize::try_from(clamp(store.sequences[0].off_base)).unwrap_or(0)] += 3;
            self.stats.rep_offset
                [usize::try_from(clamp(store.sequences[1].off_base)).unwrap_or(0)] += 1;
        }
    }

    fn collect_sample(
        &mut self,
        content: &[u8],
        sample: &[u8],
        base_params: CParams,
        params: CParams,
        workspace: &mut CompressWorkspace,
    ) {
        // C `ZDICT_countEStats` caps by the `ZSTD_getParams` window, then
        // `ZSTD_compressBlock` errors (`srcSize_wrong`) when the capped
        // size exceeds the CDict window — the sample contributes nothing.
        let base_cap = (1usize << base_params.window_log.get()).min(BLOCKSIZE_MAX as usize);
        let capped_len = sample.len().min(base_cap);
        let cdict_cap = (1usize << params.window_log.get()).min(BLOCKSIZE_MAX as usize);
        let mut shared = Self::init_shared(content, params, workspace);
        if capped_len > cdict_cap {
            return;
        }

        let mut frame = Vec::with_capacity(content.len() + capped_len);
        frame.extend_from_slice(content);
        frame.extend_from_slice(&sample[..capped_len]);
        let block_start = content.len();
        let block_end = block_start + capped_len;

        let compressible = capped_len >= MIN_PRESKIP_SIZE
            && build_sequences(BlockPipelineCtx {
                frame: &frame,
                block_start,
                block_end,
                params,
                shared: &mut shared,
                workspace: &mut *workspace,
                max_block_size: cdict_cap,
                external_seqs: None,
            })
            .is_ok()
            && {
                let mut body = Vec::new();
                match encode_compressed_body(
                    &frame[block_start..block_end],
                    &shared.matcher.literals_buf,
                    &shared.matcher.seqs,
                    &mut body,
                    EncodeBodyCtx {
                        params,
                        prev_huf: shared.prev_huf.as_ref(),
                        prev_fse: &shared.fse,
                        max_block_size: BLOCKSIZE_MAX as usize,
                        entropy: &mut workspace.entropy,
                        sequences: &mut workspace.sequences,
                    },
                ) {
                    Ok(section) => {
                        !section.declined
                            && section.size
                                < capped_len.saturating_sub(min_gain(capped_len, params.strategy))
                    }
                    Err(_) => false,
                }
            };

        if !compressible {
            return;
        }
        self.accumulate(&shared);
    }
}
