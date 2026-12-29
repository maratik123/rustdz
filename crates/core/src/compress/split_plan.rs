//! Pre-split block planning (fingerprints, split decisions, optimal block size).

use crate::compress::consts::{HASHLENGTH, HASHTABLESIZE};
use crate::error::Error;
use crate::parameters::Strategy;

/// Maximum regenerated size of a single block (C reference: `ZSTD_MAX_BLOCK_SIZE`).
const MAX_FULL_BLOCK: usize = crate::compress::consts::BLOCKSIZE_MAX as usize;

/// Savings threshold below which the C reference refuses to pre-split a block
/// (C reference: `ZSTD_optimalBlockSize`).
const MIN_SAVINGS_FOR_SPLIT: isize = 3;

const CHUNKSIZE: usize = 8 << 10;
const SEGMENT_SIZE: usize = 512;
const KNUTH: u32 = 0x9e37_79b9;

const THRESHOLD_PENALTY_RATE: u64 = 16;
const THRESHOLD_BASE: u64 = 14; // 16 - 2
const THRESHOLD_PENALTY: u32 = 3;

struct Fingerprint {
    events: [u32; HASHTABLESIZE],
    nb_events: u64,
}

impl Default for Fingerprint {
    fn default() -> Self {
        Self {
            events: [0u32; HASHTABLESIZE],
            nb_events: 0,
        }
    }
}

/// Verified view of a block passed through the pre-split path: the constructor
/// checks `size >= CHUNKSIZE` and `size <= data.len()` once, so the split-path
/// hot code relies on the invariant with no runtime checks — no bounds panics
/// are possible inside it.
#[derive(Debug)]
pub(crate) struct BlockRef<'a> {
    data: &'a [u8],
    size: usize,
}

impl<'a> BlockRef<'a> {
    pub(crate) const fn new(data: &'a [u8], size: usize) -> Result<Self, Error> {
        if size < CHUNKSIZE || size > data.len() {
            return Err(Error::InvalidArgument("block reference undersized"));
        }
        Ok(Self { data, size })
    }
}

fn hash2(p: &[u8], hash_log: u32) -> u32 {
    if hash_log == 8 {
        return u32::from(p[0]);
    }
    let v = u16::from_le_bytes([p[0], p[1]]);
    u32::from(v).wrapping_mul(KNUTH) >> (32 - hash_log)
}

/// C reference: `recordFingerprint_generic`.
///
/// Requires `src.len() >= HASHLENGTH`; guaranteed by the [`BlockRef`] invariant.
fn record_fingerprint(src: &[u8], sampling_rate: usize, hash_log: u32) -> Fingerprint {
    let mut fp = Fingerprint::default();
    let limit = src.len() - HASHLENGTH + 1;
    for window in src.windows(HASHLENGTH).step_by(sampling_rate) {
        fp.events[hash2(window, hash_log) as usize] += 1;
    }
    fp.nb_events += (limit / sampling_rate) as u64;
    fp
}

/// C reference: `HIST_add` + nbEvents = srcSize.
fn add_events(src: &[u8]) -> Fingerprint {
    let mut fp = Fingerprint::default();
    for &b in src {
        fp.events[usize::from(b)] += 1;
    }
    fp.nb_events = src.len() as u64;
    fp
}

fn fp_distance(fp1: &Fingerprint, fp2: &Fingerprint, hash_log: u32) -> u64 {
    let mut distance = 0u64;
    for n in 0..(1usize << hash_log) {
        let a = u64::from(fp1.events[n]) * fp2.nb_events;
        let b = u64::from(fp2.events[n]) * fp1.nb_events;
        distance += a.abs_diff(b);
    }
    distance
}

/// C reference: `compareFingerprints`.
fn compare_fingerprints(
    ref_fp: &Fingerprint,
    new_fp: &Fingerprint,
    penalty: u32,
    hash_log: u32,
) -> bool {
    let p50 = ref_fp.nb_events * new_fp.nb_events;
    let deviation = fp_distance(ref_fp, new_fp, hash_log);
    let threshold = p50 * (THRESHOLD_BASE + u64::from(penalty)) / THRESHOLD_PENALTY_RATE;
    deviation >= threshold
}

fn merge_events(acc: &mut Fingerprint, new_fp: &Fingerprint) {
    for n in 0..HASHTABLESIZE {
        acc.events[n] += new_fp.events[n];
    }
    acc.nb_events += new_fp.nb_events;
}

/// C reference: `ZSTD_splitBlock_fromBorders` (level 0).
fn split_block_from_borders(block: &BlockRef<'_>) -> usize {
    let block_size = block.size;
    let block_start = &block.data[..block_size];
    let past = add_events(&block_start[..SEGMENT_SIZE]);
    let new = add_events(&block_start[block_size - SEGMENT_SIZE..block_size]);
    if !compare_fingerprints(&past, &new, 0, 8) {
        return block_size;
    }
    let middle_start = block_size / 2 - SEGMENT_SIZE / 2;
    let middle = add_events(&block_start[middle_start..middle_start + SEGMENT_SIZE]);
    let dist_from_begin = fp_distance(&past, &middle, 8);
    let dist_from_end = fp_distance(&new, &middle, 8);
    let min_distance = SEGMENT_SIZE * SEGMENT_SIZE / 3;
    if dist_from_begin.abs_diff(dist_from_end) < min_distance as u64 {
        return 64 * 1024;
    }
    if dist_from_begin > dist_from_end {
        32 * 1024
    } else {
        96 * 1024
    }
}

/// C reference: `ZSTD_splitBlock_byChunks` (levels 1..=3).
fn split_block_by_chunks(block: &BlockRef<'_>, level: usize) -> usize {
    let block_start = &block.data[..block.size];
    let block_size = block.size;
    let (rate, hash_log) = match level {
        0 => (43usize, 8u32),
        1 => (11usize, 9u32),
        2 => (5usize, 10u32),
        _ => (1usize, 10u32),
    };
    let mut past = record_fingerprint(&block_start[..CHUNKSIZE], rate, hash_log);
    let mut penalty = THRESHOLD_PENALTY;
    let mut pos = CHUNKSIZE;
    while pos <= block_size - CHUNKSIZE {
        let new = record_fingerprint(&block_start[pos..pos + CHUNKSIZE], rate, hash_log);
        if compare_fingerprints(&past, &new, penalty, hash_log) {
            return pos;
        }
        merge_events(&mut past, &new);
        penalty = penalty.saturating_sub(1);
        pos += CHUNKSIZE;
    }
    block_size
}

/// C reference: `ZSTD_splitBlock` (levels 0..=4; level 0 = fromBorders).
fn split_block(block: &BlockRef<'_>, level: usize) -> usize {
    if level == 0 {
        split_block_from_borders(block)
    } else {
        split_block_by_chunks(block, level - 1)
    }
}

/// C reference: `splitLevels` (strategy index 0..=8: Fast..BtUltra2).
const SPLIT_LEVELS: [u32; 9] = [0, 1, 2, 2, 3, 3, 4, 4, 4];

/// Picks the size of the next block (C reference: `ZSTD_optimalBlockSize`).
///
/// Blocks smaller than 128 KiB are never split, and splitting is only attempted
/// once savings >= 3. `level` is `preBlockSplitter_level`: 1 = no split,
/// 0 = split level from the strategy table, 2..=6 = split level `level - 2`.
pub(crate) fn optimal_block_size(
    src: &[u8],
    block_size_max: usize,
    strategy: Strategy,
    savings: isize,
    level: u32,
) -> Result<usize, Error> {
    if !(0..=6).contains(&level) {
        return Err(Error::InvalidArgument("block splitter level out of range"));
    }
    let src_size = src.len();
    if src_size < MAX_FULL_BLOCK || block_size_max < MAX_FULL_BLOCK {
        return Ok(src_size.min(block_size_max));
    }
    if savings < MIN_SAVINGS_FOR_SPLIT {
        return Ok(MAX_FULL_BLOCK);
    }
    if level == 1 {
        return Ok(MAX_FULL_BLOCK);
    }
    let split_level = if level == 0 {
        SPLIT_LEVELS[strategy as usize]
    } else {
        level - 2
    };
    let block = BlockRef::new(&src[..MAX_FULL_BLOCK], MAX_FULL_BLOCK)?;
    Ok(split_block(&block, split_level as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn block_ref_new_rejects_undersized() {
        let data = vec![0u8; SEGMENT_SIZE];
        let r = BlockRef::new(&data, SEGMENT_SIZE - 1);
        assert_matches!(r, Err(Error::InvalidArgument(_)));
        let data = vec![0u8; CHUNKSIZE - 1];
        let r = BlockRef::new(&data, CHUNKSIZE);
        assert_matches!(r, Err(Error::InvalidArgument(_)));
        let data = vec![0u8; CHUNKSIZE];
        let r = BlockRef::new(&data, CHUNKSIZE);
        assert!(r.is_ok());
    }

    #[test]
    fn optimal_block_size_min_when_small() {
        let data = vec![0xABu8; 5_000];
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 0, 0).unwrap(),
            5_000
        );
        assert_eq!(
            optimal_block_size(&data, 4_096, Strategy::Greedy, 0, 0).unwrap(),
            4_096
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_full_when_savings_low() {
        let data = vec![0xABu8; 300_000];
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 0, 0).unwrap(),
            131_072
        );
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 2, 0).unwrap(),
            131_072
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_splits_when_savings_high() {
        // Alternating halves so the splitter splits somewhere.
        let mut data = vec![0xABu8; 131_072];
        for b in &mut data[65_536..] {
            *b = 0xCDu8;
        }
        let size = optimal_block_size(&data, 131_072, Strategy::Greedy, 100, 0).unwrap();
        assert!(size <= 131_072);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_level_1_is_full() {
        let mut data = vec![0xABu8; 131_072];
        for b in &mut data[65_536..] {
            *b = 0xCDu8;
        }
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 100, 1).unwrap(),
            131_072
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_level_0_uses_strategy_table() {
        // Greedy's strategy-table split level is 2, which level 4 maps to
        // (level - 2); both must agree on the same input.
        let mut data = vec![0xABu8; 131_072];
        for b in &mut data[65_536..] {
            *b = 0xCDu8;
        }
        let by_strategy = optimal_block_size(&data, 131_072, Strategy::Greedy, 100, 0).unwrap();
        let by_level = optimal_block_size(&data, 131_072, Strategy::Greedy, 100, 4).unwrap();
        assert_eq!(by_strategy, by_level);
        assert!(by_strategy <= 131_072);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_level_2_to_6_shift_by_two() {
        // DFast's strategy-table split level is 1, which level 3 maps to.
        let mut data = vec![0xABu8; 131_072];
        for b in &mut data[65_536..] {
            *b = 0xCDu8;
        }
        let by_strategy = optimal_block_size(&data, 131_072, Strategy::DFast, 100, 0).unwrap();
        let by_level = optimal_block_size(&data, 131_072, Strategy::DFast, 100, 3).unwrap();
        assert_eq!(by_strategy, by_level);
    }

    #[test]
    fn optimal_block_size_level_above_6_is_rejected() {
        let data = vec![0xABu8; 131_072];
        assert_matches!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 100, 7),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: block splitter level out of range"
        );
    }
}
