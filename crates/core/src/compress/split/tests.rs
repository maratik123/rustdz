use super::super::params::params_for_level_and_size;
use super::encode::{
    PartitionCtx, PartitionState, SplitBlockInput, encode_partition, encode_single_block,
    encode_split_block, resolve_partition_repcodes,
};
use super::estimate::{
    BlockSplitCtx, DeriveBlockSplitsInput, count_seq_store_literals_bytes,
    count_seq_store_match_bytes, derive_block_splits, derive_block_splits_helper,
    estimate_literals_section, estimate_sequences, literal_offsets, nb_seq_header_bytes,
    splitter_enabled,
};
use crate::common::{REP_START, REP_START_LEN};
use crate::compress::block::{FrameShared, PrevHufTable};
use crate::compress::consts::MAX_NB_BLOCK_SPLITS;
use crate::compress::histogram::histogram;
use crate::compress::huffman::{
    build_table as build_huf_table, estimate_compressed_size, optimal_huff_log,
};
use crate::compress::sequences::{CompressSeq, FseEntropy, RepeatMode};
use crate::parameters::Strategy;
use crate::workspace::{BlockScratch, EntropyScratch, SequenceScratch};
use std::num::NonZeroU8;

#[test]
fn splitter_enabled_for_btopt_window_17() {
    let p = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    assert!(splitter_enabled(&p));
}

#[test]
fn splitter_disabled_for_btlazy2_window_17() {
    let p = params_for_level_and_size(
        10,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    assert!(!splitter_enabled(&p));
}

#[test]
fn splitter_disabled_for_narrow_window() {
    let p = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(16).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    assert!(!splitter_enabled(&p));
}

#[test]
fn derive_block_splits_refuses_few_sequences() {
    let seqs: Vec<CompressSeq> = (0..4)
        .map(|_| CompressSeq::plain(2, 4, 8).unwrap())
        .collect();
    let literals = vec![0u8; 8];
    let p = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut splits = Vec::new();
    let mut lit_prefix = Vec::new();
    derive_block_splits(DeriveBlockSplitsInput {
        sequences: &seqs,
        literals: &literals,
        params: &p,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        entropy: &mut EntropyScratch::default(),
        splits_out: &mut splits,
        lit_prefix_out: &mut lit_prefix,
    })
    .unwrap();
    assert_eq!(splits, []);
}

#[test]
fn derive_block_splits_caps_splits() {
    let seqs: Vec<CompressSeq> = (0..2000)
        .map(|i| {
            CompressSeq::plain(
                u32::try_from(i % 37).unwrap() % 40,
                u32::try_from(i % 1000 + 3).unwrap(),
                4,
            )
            .unwrap()
        })
        .collect();
    let literals = vec![0u8; 2000 * 40];
    let p = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut entropy = EntropyScratch::default();
    let mut splits = Vec::new();
    let mut lit_prefix = Vec::new();
    derive_block_splits(DeriveBlockSplitsInput {
        sequences: &seqs,
        literals: &literals,
        params: &p,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        entropy: &mut entropy,
        splits_out: &mut splits,
        lit_prefix_out: &mut lit_prefix,
    })
    .unwrap();
    assert!(splits.len() <= MAX_NB_BLOCK_SPLITS);
}

#[test]
fn count_bytes_sums_literals_and_matches() {
    let seqs = vec![
        CompressSeq::plain(3, 4, 10).unwrap(),
        CompressSeq::plain(5, 2, 7).unwrap(),
    ];
    assert_eq!(count_seq_store_literals_bytes(&seqs), 8);
    assert_eq!(count_seq_store_match_bytes(&seqs), 17);
}

fn mixed_literals() -> Vec<u8> {
    // > 63 bytes, dominant symbol + mixed tail — reaches the FSE path.
    let mut lit = vec![0u8; 1200];
    for (i, item) in lit.iter_mut().enumerate() {
        if i % 10 == 0 {
            *item = 1 + u8::try_from(i % 20).unwrap();
        }
    }
    lit
}

fn max_symbol_value(counts: &[u32; 256]) -> usize {
    let mut max = 255usize;
    while max > 0 && counts[max] == 0 {
        max -= 1;
    }
    max
}

#[test]
fn estimate_literals_section_rle_for_single_symbol() {
    let lit = vec![7u8; 200];
    assert_eq!(
        estimate_literals_section(&lit, None, Strategy::BtOpt, &mut EntropyScratch::default()),
        1
    );
}

#[test]
fn estimate_literals_section_basic_for_small_input() {
    let lit: Vec<u8> = (0..40).map(|i| u8::try_from(i).unwrap()).collect();
    assert_eq!(
        estimate_literals_section(&lit, None, Strategy::BtOpt, &mut EntropyScratch::default()),
        lit.len()
    );
}

#[test]
fn estimate_literals_section_compressed_path() {
    let lit = mixed_literals();
    let mut entropy = EntropyScratch::default();
    let est = estimate_literals_section(&lit, None, Strategy::BtOpt, &mut entropy);
    assert!(est > 0 && est < lit.len());
}

#[test]
fn estimate_literals_section_repeat_valid_reuses_table() {
    let lit = mixed_literals();
    let counts = histogram(&lit);
    let max = max_symbol_value(&counts);
    let mut entropy = EntropyScratch::default();
    let huff_log = optimal_huff_log(&counts, max, lit.len(), 11, false, &mut entropy);
    let table = build_huf_table(&counts, huff_log).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Valid,
    };
    let est = estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy);
    assert!(est > 0 && est <= lit.len());
}

#[test]
fn estimate_literals_section_repeat_check_valid() {
    let lit = mixed_literals();
    let counts = histogram(&lit);
    let max = max_symbol_value(&counts);
    let mut entropy = EntropyScratch::default();
    let huff_log = optimal_huff_log(&counts, max, lit.len(), 11, false, &mut entropy);
    let table = build_huf_table(&counts, huff_log).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Check,
    };
    let est = estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy);
    assert!(est > 0);
}

#[test]
fn estimate_literals_section_repeat_check_invalid_falls_back() {
    // Previous table built from a different histogram (symbols 5/50/100) —
    // validation against the mixed counts fails.
    let mut counts = [0u32; 256];
    counts[5] = 200;
    counts[50] = 50;
    counts[100] = 50;
    let table = build_huf_table(&counts, 11).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Check,
    };
    let lit = mixed_literals();
    let mut entropy = EntropyScratch::default();
    let est = estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy);
    assert!(est > 0);
}

#[test]
fn derive_block_splits_helper_splits_when_halves_cheaper() {
    // 800 sequences spread across two similar halves; literals = mostly one symbol.
    let mut seqs = Vec::new();
    for i in 0..800usize {
        seqs.push(
            CompressSeq::plain(
                u32::try_from(i % 8).unwrap() % 8,
                u32::try_from(i % 1000 + 3).unwrap(),
                4,
            )
            .unwrap(),
        );
    }
    let literals = vec![
        0u8;
        seqs.iter()
            .map(|s| s.literals_length as usize)
            .sum::<usize>()
    ];
    let params = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut out = Vec::new();
    let mut lit_prefix = Vec::new();
    literal_offsets(&seqs, &mut lit_prefix);
    let ctx = BlockSplitCtx {
        sequences: &seqs,
        literals: &literals,
        lit_prefix: &lit_prefix,
        params: &params,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
    };
    let mut entropy = EntropyScratch::default();
    derive_block_splits_helper(&mut out, 0, seqs.len(), &ctx, &mut entropy).unwrap();
    assert_ne!(out, Vec::<usize>::new());
    assert!(out.len() <= MAX_NB_BLOCK_SPLITS);
}

#[test]
fn resolve_partition_repcodes_rewrites_mismatched_repcodes() {
    let mut d = REP_START;
    let mut c = [2, 3, 4];
    let mut seqs = vec![CompressSeq {
        literals_length: 1,
        off_base: REP_START_LEN,
        match_length: 4,
    }];
    resolve_partition_repcodes(&mut seqs, &mut d, &mut c);
    // ll0 = 0; adjusted = 2; d_raw = repcode_value([1,4,8], 2) = 8;
    // c_raw = repcode_value([2,3,4], 2) = 4; rewrite to c_raw + REP_START_LEN.
    assert_eq!(seqs[0].off_base, 4 + REP_START_LEN);
}

#[test]
fn resolve_partition_repcodes_leaves_plain_offsets_alone() {
    let mut d = REP_START;
    let mut c = REP_START;
    let mut seqs = vec![CompressSeq {
        literals_length: 2,
        off_base: 10,
        match_length: 4,
    }];
    resolve_partition_repcodes(&mut seqs, &mut d, &mut c);
    assert_eq!(seqs[0].off_base, 10);
}

#[test]
fn encode_split_block_produces_block_with_splits() {
    // End-to-end through encode_split_block with a split-producing input.
    // Two visually different literal regions and a long sequence chain.
    let mut data = Vec::new();
    for rep in 0..4 {
        for i in 0..2000usize {
            data.push(if rep % 2 == 0 {
                u8::try_from((i % 200 + i / 1000) % 255).unwrap()
            } else {
                u8::try_from(i % 255).unwrap()
            });
        }
    }
    let params = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut sequences = Vec::new();
    let mut literals = Vec::new();
    let mut pos = 0usize;
    // simple frame scanner: emit plain sequences with a fixed offset
    while pos < data.len() {
        let length = 8usize.min(data.len() - pos);
        let offset = 4usize.min(pos + 1);
        literals.extend_from_slice(&data[pos..pos]);
        sequences.push(
            CompressSeq::plain(
                0,
                u32::try_from(offset).unwrap(),
                u32::try_from(length).unwrap(),
            )
            .unwrap(),
        );
        pos += length;
    }
    let input = SplitBlockInput {
        data: &data,
        last_block: true,
        first_block: true,
        params,
    };
    let mut shared = FrameShared::default();
    shared.matcher.literals_buf = literals;
    shared.matcher.seqs = sequences;
    let mut block = BlockScratch::default();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let out = encode_split_block(
        &input,
        &mut shared,
        &mut block,
        128 * 1024,
        &mut entropy,
        &mut seq_scratch,
    )
    .unwrap();
    assert_ne!(out, Vec::<u8>::new());
}

#[test]
fn encode_partition_resolves_repcode_when_d_and_c_diverge() {
    // Partition-simulated state after a split: dRep and cRep have diverged
    // (dRep was reset on a raw/RLE partition, cRep kept advancing). The
    // repcode must be rewritten to the compression-history raw offset.
    let data: Vec<u8> = vec![1, 2, 3, 4, 5];
    let input = SplitBlockInput {
        data: &data,
        last_block: true,
        first_block: false,
        params: params_for_level_and_size(
            22,
            1_048_576,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            crate::compress::params::ParamOverrides::default(),
        )
        .unwrap(),
    };
    let mut shared = FrameShared::default();
    shared.matcher.literals_buf = vec![0u8];
    shared.matcher.seqs = vec![CompressSeq {
        literals_length: 1,
        off_base: REP_START_LEN,
        match_length: 4,
    }];
    let mut block = BlockScratch::default();
    let mut out = Vec::new();
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: [1, 4, 8],
        c_rep: [2, 3, 4],
    };
    let mut ctx = PartitionCtx {
        input: &input,
        state: &mut state,
        boundary: 1,
        last_partition: true,
        shared: &mut shared,
        block: &mut block,
        max_block_size: 128 * 1024,
        entropy: &mut EntropyScratch::default(),
        seq_scratch: &mut SequenceScratch::default(),
    };
    encode_partition(&mut ctx).unwrap();
    // ll0 = 0; adjusted = 2; d_raw = repcode_value([1,4,8], 2) = 8;
    // c_raw = repcode_value([2,3,4], 2) = 4; rewrite to 4 + REP_START_LEN.
    assert_eq!(ctx.block.repaired_seqs[0].off_base, 4 + REP_START_LEN);
    // The 5-byte partition falls back to raw (minGain), resetting dRep
    // to its original value, as on a raw block.
    assert_eq!(ctx.state.d_rep, [1, 4, 8]);
}

#[test]
fn encode_split_block_carries_partition_d_rep_across_calls() {
    // Split-producing sequence set (same shape as
    // derive_block_splits_helper_splits_when_halves_cheaper).
    let mut seqs = Vec::new();
    for i in 0..800usize {
        seqs.push(
            CompressSeq::plain(
                u32::try_from(i % 8).unwrap(),
                u32::try_from(i % 1000 + 3).unwrap(),
                4,
            )
            .unwrap(),
        );
    }
    let lit_len: usize = seqs.iter().map(|s| s.literals_length as usize).sum();
    let src_len = lit_len + seqs.len() * 4;
    let data = vec![0u8; src_len + 100];
    let params = params_for_level_and_size(
        22,
        1_048_576,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = FrameShared {
        row_rep: [1, 4, 8],
        ..Default::default()
    };
    shared.matcher.literals_buf = vec![0u8; lit_len];
    shared.matcher.seqs = seqs;
    let mut block = BlockScratch::default();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let first_input = SplitBlockInput {
        data: &data,
        last_block: false,
        first_block: true,
        params,
    };
    let out = encode_split_block(
        &first_input,
        &mut shared,
        &mut block,
        128 * 1024,
        &mut entropy,
        &mut seq_scratch,
    )
    .unwrap();
    assert_ne!(out, Vec::<u8>::new());
    assert_ne!(
        shared.matcher.splits,
        Vec::<usize>::new(),
        "split path must be taken"
    );
    let first_d_rep = shared.row_rep;
    assert_ne!(first_d_rep, [1, 4, 8], "final dRep must be written back");
    let second_input = SplitBlockInput {
        data: &data,
        last_block: true,
        first_block: false,
        params,
    };
    let out = encode_split_block(
        &second_input,
        &mut shared,
        &mut block,
        128 * 1024,
        &mut entropy,
        &mut seq_scratch,
    )
    .unwrap();
    assert_ne!(out, Vec::<u8>::new());
    assert_ne!(
        shared.matcher.splits,
        Vec::<usize>::new(),
        "split path must be taken"
    );
    // Same seqs and dRep == cRep seeding on both calls: the write-back
    // is deterministic and the second call must reproduce it.
    assert_eq!(shared.row_rep, first_d_rep);
}

#[test]
fn estimate_literals_section_small_with_repeat_valid() {
    // Repeat==Valid relaxes min_lit_size to 6; lit_size 6 falls in the basic path.
    let lit = vec![1u8; 6];
    let counts = histogram(&mixed_literals());
    let max = max_symbol_value(&counts);
    let mut entropy = EntropyScratch::default();
    let huff_log = optimal_huff_log(
        &counts,
        max,
        mixed_literals().len(),
        11,
        false,
        &mut entropy,
    );
    let table = build_huf_table(&counts, huff_log).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Valid,
    };
    assert_eq!(
        estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy),
        6
    );
}

#[test]
fn estimate_literals_section_basic_when_histogram_flat() {
    // 1000 bytes, 100 distinct symbols x 10 each: largest=10 <= (1000>>7)+4=11 -> basic.
    let mut lit = Vec::new();
    for _ in 0..10 {
        for i in 0..100u8 {
            lit.push(i);
        }
    }
    assert_eq!(
        estimate_literals_section(&lit, None, Strategy::BtOpt, &mut EntropyScratch::default()),
        lit.len()
    );
}

#[test]
fn estimate_literals_section_repeat_reuses_table_exactly() {
    let lit = mixed_literals();
    let counts = histogram(&lit);
    let max = max_symbol_value(&counts);
    let mut entropy = EntropyScratch::default();
    let huff_log = optimal_huff_log(&counts, max, lit.len(), 11, false, &mut entropy);
    let table = build_huf_table(&counts, huff_log).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Valid,
    };
    let est = estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy);
    // Single-stream is false (lit_size >= 256): header 3 + 1 (1024) = 4, est = old+6+4.
    let old = estimate_compressed_size(&prev.table, &counts, max);
    assert_eq!(est, old + 6 + 4);
}

#[test]
fn estimate_literals_section_repeat_check_valid_reuses_table() {
    let lit = mixed_literals();
    let counts = histogram(&lit);
    let max = max_symbol_value(&counts);
    let mut entropy = EntropyScratch::default();
    let huff_log = optimal_huff_log(&counts, max, lit.len(), 11, false, &mut entropy);
    let table = build_huf_table(&counts, huff_log).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Check,
    };
    let est = estimate_literals_section(&lit, Some(&prev), Strategy::BtOpt, &mut entropy);
    let old = estimate_compressed_size(&prev.table, &counts, max);
    assert!(est <= lit.len());
    assert!(est == old + 6 + 4 || est > old);
}

#[test]
fn estimate_sequences_empty_seqs_header_only() {
    let est = estimate_sequences(
        &[],
        &FseEntropy::default(),
        Strategy::BtOpt,
        &mut EntropyScratch::default(),
    )
    .unwrap();
    assert_eq!(est, nb_seq_header_bytes(0));
}

#[test]
fn estimate_sequences_with_seqs_nonzero() {
    let seqs = vec![
        CompressSeq::plain(1, 4, 8).unwrap(),
        CompressSeq::plain(3, 8, 12).unwrap(),
    ];
    let est = estimate_sequences(
        &seqs,
        &FseEntropy::default(),
        Strategy::BtOpt,
        &mut EntropyScratch::default(),
    )
    .unwrap();
    assert!(est > nb_seq_header_bytes(2));
}

fn encode_partition_test(
    data: &[u8],
    seqs: Vec<CompressSeq>,
    literals: Vec<u8>,
    first_block: bool,
) -> Vec<u8> {
    let input = SplitBlockInput {
        data,
        last_block: true,
        first_block,
        params: params_for_level_and_size(
            22,
            1_048_576,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            crate::compress::params::ParamOverrides::default(),
        )
        .unwrap(),
    };
    let mut shared = FrameShared::default();
    shared.matcher.literals_buf = literals;
    shared.matcher.seqs = seqs;
    let mut block = BlockScratch::default();
    let mut out = Vec::new();
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: [0, 0, 0],
        c_rep: [0, 0, 0],
    };
    let mut ctx = PartitionCtx {
        input: &input,
        state: &mut state,
        boundary: 1,
        last_partition: true,
        shared: &mut shared,
        block: &mut block,
        max_block_size: 128 * 1024,
        entropy: &mut EntropyScratch::default(),
        seq_scratch: &mut SequenceScratch::default(),
    };
    encode_partition(&mut ctx).unwrap();
    out
}

fn encode_single_block_test(
    data: &[u8],
    seqs: Vec<CompressSeq>,
    literals: Vec<u8>,
    first_block: bool,
) -> Vec<u8> {
    let input = SplitBlockInput {
        data,
        last_block: true,
        first_block,
        params: params_for_level_and_size(
            22,
            1_048_576,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            crate::compress::params::ParamOverrides::default(),
        )
        .unwrap(),
    };
    let mut shared = FrameShared::default();
    shared.matcher.literals_buf = literals;
    shared.matcher.seqs = seqs;
    let mut block = BlockScratch::default();
    encode_single_block(
        &input,
        &mut shared,
        &mut block,
        128 * 1024,
        &mut EntropyScratch::default(),
        &mut SequenceScratch::default(),
    )
    .unwrap()
}

fn incompressible_data() -> Vec<u8> {
    let mut data = Vec::new();
    let mut state = 1u32;
    for _ in 0..1000 {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        data.push(u8::try_from((state >> 16) & 0xff).unwrap());
    }
    data
}

#[test]
fn encode_single_block_promotes_all_identical_non_first_to_rle() {
    let data = vec![b'A'; 100];
    let seqs = vec![CompressSeq::plain(0, 4, 100).unwrap()];
    let out = encode_single_block_test(&data, seqs, Vec::new(), false);
    // Block kind 1 (RLE), 3-byte header + one body byte.
    assert_eq!(out.len(), 4);
    assert_eq!((out[0] >> 1) & 3, 1);
    assert_eq!(out[3], b'A');
}

#[test]
fn encode_single_block_falls_back_to_raw_when_incompressible() {
    let data = incompressible_data();
    let seqs = vec![CompressSeq::plain(999, 4, 1).unwrap()];
    let out = encode_single_block_test(&data, seqs, data[..999].to_vec(), false);
    // Block kind 0 (raw), 3-byte header + the whole block verbatim.
    assert_eq!(out.len(), 1003);
    assert_eq!((out[0] >> 1) & 3, 0);
    assert_eq!(&out[3..], &data[..]);
}

#[test]
fn encode_partition_falls_back_to_raw_when_incompressible() {
    let data = incompressible_data();
    let seqs = vec![CompressSeq::plain(999, 4, 1).unwrap()];
    let out = encode_partition_test(&data, seqs, data[..999].to_vec(), false);
    assert_eq!(out.len(), 1003);
    assert_eq!((out[0] >> 1) & 3, 0);
    assert_eq!(&out[3..], &data[..]);
}

#[test]
fn encode_partition_emits_rle_block_for_identical_data() {
    let data = vec![b'A'; 100];
    let seqs = vec![CompressSeq::plain(0, 4, 100).unwrap()];
    let literals: Vec<u8> = Vec::new();
    let out = encode_partition_test(&data, seqs, literals, false);
    assert_eq!(out.len(), 4);
    assert_eq!((out[0] >> 1) & 3, 1);
    assert_eq!(out[3], b'A');
}

#[test]
fn encode_partition_many_identical_sequences_stay_compressed_not_rle() {
    // 11.3.8.6: a partition has >= 150 sequences (MIN_SEQUENCES_BLOCK_SPLITTING
    // = 300, dyadic midpoint). Even a fabricated all-identical store with
    // 150 sequences of (lit 0, off 1, ml 4) must not take the RLE path:
    // its compressed section is 45 bytes (> RLE_MAX_LENGTH = 25), so the
    // `section.size < RLE_MAX_LENGTH` condition fails. Pins the size barrier
    // that a >= 150-sequence partition cannot cross, complementing the
    // 1-sequence RLE tests above (which use boundary = 1).
    let n = 150usize;
    let data = vec![b'A'; n * 4];
    let seqs: Vec<CompressSeq> = (0..n)
        .map(|_| CompressSeq::plain(0, 1, 4).unwrap())
        .collect();
    let input = SplitBlockInput {
        data: &data,
        last_block: true,
        first_block: false,
        params: params_for_level_and_size(
            22,
            1_048_576,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            crate::compress::params::ParamOverrides::default(),
        )
        .unwrap(),
    };
    let mut shared = FrameShared::default();
    shared.matcher.literals_buf = Vec::new();
    shared.matcher.seqs = seqs;
    let mut block = BlockScratch::default();
    let mut out = Vec::new();
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: [0, 0, 0],
        c_rep: [0, 0, 0],
    };
    let mut ctx = PartitionCtx {
        input: &input,
        state: &mut state,
        boundary: n,
        last_partition: true,
        shared: &mut shared,
        block: &mut block,
        max_block_size: 128 * 1024,
        entropy: &mut EntropyScratch::default(),
        seq_scratch: &mut SequenceScratch::default(),
    };
    encode_partition(&mut ctx).unwrap();
    // Compressed kind (2), not RLE (1): the 150-sequence section exceeds
    // RLE_MAX_LENGTH, so the RLE promotion cannot fire.
    assert_eq!((out[0] >> 1) & 3, 2);
    assert!(out.len() > 3 + 25);
}

#[test]
fn encode_partition_plain_path_output_nonempty() {
    let mut data = Vec::new();
    for i in 0..64usize {
        data.push(u8::try_from(i % 64).unwrap());
    }
    let seqs = vec![CompressSeq::plain(0, 4, 64).unwrap()];
    let literals = Vec::new();
    let out = encode_partition_test(&data, seqs, literals, true);
    assert_ne!(out, []);
}
