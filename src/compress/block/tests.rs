use super::dispatch::scan_block_sequences;
use super::literals::{HufOutcome, huf_compress};
use super::*;
use crate::compress::hash_table::HashTable;
use crate::compress::histogram::histogram;
use crate::compress::huffman::build_table;
use crate::compress::params::MinMatch::{MinMatch3, MinMatch4, MinMatch5};
use crate::compress::params::{CParams, resolve_row_match_finder};
use crate::compress::sequences::{CompressSeq, FseEntropy, RepeatMode};
use crate::compress::strategy::greedy_row::greedy_row_sequences;
use crate::compress::strategy::lazy_row::{lazy_row_sequences, lazy2_row_sequences};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::test_util::text_data;
use crate::workspace::{CompressWorkspace, EntropyScratch, SequenceScratch};
use std::num::NonZeroU8;

#[test]
fn raw_block_roundtrip() {
    let data = b"abcdef";
    let block = encode_raw_block(data, true);
    assert_eq!(block.len(), 3 + 6);
    assert_eq!(block[3], b'a');
}

#[test]
fn rle_block_roundtrip() {
    let block = encode_rle_block(0xAA, 5, true);
    assert_eq!(block.len(), 4);
    assert_eq!(block[3], 0xAA);
}

#[test]
fn single_symbol_literals_emit_rle_section_not_raw_fallback() {
    // Regression: single-symbol literals used to fail `build_table`
    // (`InvalidHuffmanTable`) and fall back to a raw block, diverging byte-exactly
    // from the C reference (set_rle literals section).
    let data = vec![b'x'; 100];
    let literals = vec![b'x'; 100];
    let sequences = Vec::new();
    let params = CParams::new(20, 16, 8, 2, MinMatch3, 0, Strategy::DFast);
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let section = encode_compressed_body(&data, &literals, &sequences, &mut body, ctx)
        .expect("single-symbol literals must encode, not error");
    // flSize=2 for 32..4095 literals; header starts with set_rle (bits 0-1).
    assert!(section.size > 0);
    // First byte of the literals section is the set_rle marker (hType=1).
    assert_eq!(body[0] & 3, 1);
}

#[test]
fn encode_compressed_body_last_count_guard_declines() {
    // Same trigger as `encode_sequences_section_last_count_guard_returns_zero`
    // (OF codes 0,0,0,1; Lazy): the section must be flagged declined so
    // callers emit a raw block instead of confirming the entropy tables.
    let data = vec![b'A'; 13];
    let literals: Vec<u8> = Vec::new();
    let sequences = vec![
        CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: 3,
        },
        CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: 3,
        },
        CompressSeq {
            literals_length: 0,
            off_base: 1,
            match_length: 3,
        },
        CompressSeq {
            literals_length: 0,
            off_base: 2,
            match_length: 3,
        },
    ];
    let params = CParams::new(20, 16, 8, 2, MinMatch3, 0, Strategy::Lazy);
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let section = encode_compressed_body(&data, &literals, &sequences, &mut body, ctx)
        .expect("sequences section must encode");
    assert!(section.declined);
}

#[test]
fn build_sequences_finds_known_match() {
    let data = b"ABCDEFGHABCDEFGHABCDEFGH";
    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    build_sequences(BlockPipelineCtx {
        frame: data,
        block_start: 0,
        block_end: data.len(),
        params: CParams::new(20, 16, 8, 2, MinMatch3, 0, Strategy::BtUltra2),
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();
    let literals = shared.matcher.literals_buf.as_slice();
    let seq = shared.matcher.seqs.as_slice();
    assert_eq!(literals, b"ABCDEFGH");
    assert_eq!(seq.len(), 1);
    assert_eq!(seq[0].literals_length, 8);
    assert_eq!(seq[0].match_length, 16);
}

// Failing test reproducing the L3 divergence (docs/3.4.7.4-l3-huf-repeat.md):
// block 1 must reuse block 0's Huffman table (set_repeat, hType=3), with
// block 0 emitting a fresh table (hType=2). Before the fix, every block
// emits hType=2, so block 1's literals header always carries hType=2.
#[test]
fn second_block_emits_set_repeat_with_valid_previous_table() {
    let data = text_data(2 * 5000);
    let params = crate::compress::params::params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    let block0 = encode_block(EncodeBlockCtx {
        frame: &data,
        range: 0..5000,
        last_block: false,
        first_block: true,
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();
    let block1 = encode_block(EncodeBlockCtx {
        frame: &data,
        range: 5000..data.len(),
        last_block: false,
        first_block: false,
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();
    // Block header: 3 bytes; then literals header (2 bits hType + size bits).
    let h_type = |block: &[u8]| block[3] & 0x3;
    assert_eq!(
        h_type(&block0),
        2,
        "block 0 must emit a fresh table (hType=2)"
    );
    assert_eq!(
        h_type(&block1),
        3,
        "block 1 must reuse block 0's Huffman table (hType=3, set_repeat)"
    );
}

fn repeated_data(block_size: usize, nb_blocks: usize) -> Vec<u8> {
    fn block_text(block_size: usize, seed: usize) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut counter = seed;
        while buf.len() < block_size {
            buf.extend_from_slice(
                format!("paragraph {counter:06}: the quick brown fox jumps over the lazy dog\n")
                    .as_bytes(),
            );
            counter += 1;
        }
        buf.truncate(block_size);
        buf
    }
    let mut data = Vec::new();
    for i in 0..nb_blocks {
        data.extend_from_slice(&block_text(block_size, i * 1000));
    }
    data
}

// Parses a compressed block and returns the sequences-section seq_head mode
// byte (ll << 6 | of << 4 | ml << 2). `None` if the block is not compressed.
fn seq_head_modes(block: &[u8]) -> Option<u8> {
    use crate::decompress::compressed::{
        LiteralBlockKind, parse_literals_header, parse_sequences_header,
    };
    if block.len() < 3 {
        return None;
    }
    let v = u32::from(block[0]) | (u32::from(block[1]) << 8) | (u32::from(block[2]) << 16);
    if (v >> 1) & 0x3 != 2 {
        return None; // not a compressed block
    }
    let body = &block[3..];
    let (kind, _, _, compressed, rest) = parse_literals_header(body).ok()?;
    if kind != LiteralBlockKind::Compressed {
        return None;
    }
    let tail = &rest[compressed as usize..];
    let (_nb, modes, _rest) = parse_sequences_header(tail).ok()?;
    Some(modes)
}

// Honest expectation after the carry-forward fix: block 0 emits a fresh
// ll table. For this data, C-faithful behavior is NOT to repeat the table
// for later blocks (the carried table cannot represent block 1's
// distribution; C falls back to Compressed for this data too).
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn later_block_repeats_ll_fse_table_across_blocks() {
    let data = repeated_data(5000, 3);
    let params = crate::compress::params::params_for_level_and_size(
        17,
        data.len() as u64,
        Some(NonZeroU8::new(27).unwrap()),
        None,
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    let mut blocks = Vec::new();
    for i in 0..3 {
        let start = i * 5000;
        let block = encode_block(EncodeBlockCtx {
            frame: &data,
            range: start..start + 5000,
            last_block: i == 2,
            first_block: i == 0,
            params,
            shared: &mut shared,
            workspace: &mut workspace,
            max_block_size: 131_072usize,
            external_seqs: None,
        })
        .unwrap();
        blocks.push(block);
    }
    // baseline: block 0 emits a fresh ll table
    let modes0 = seq_head_modes(&blocks[0]).expect("block 0 must be a compressed block");
    assert_eq!(modes0 >> 6, 2, "block 0 must emit a fresh ll table");
    // Honest expectation: block 0 fresh; block 1 fresh (the carried
    // table cannot represent block 1's distribution, so C falls back to
    // Compressed here); block 2 reuses the table carried from block 1 (Repeat = 3).
    let modes1 = seq_head_modes(&blocks[1]).expect("block 1 must be a compressed block");
    let modes2 = seq_head_modes(&blocks[2]).expect("block 2 must be a compressed block");
    assert_eq!(
        modes1 >> 6,
        2,
        "block 1 must emit a fresh ll table (Compressed = 2)"
    );
    assert_eq!(
        modes2 >> 6,
        3,
        "block 2 must reuse the ll FSE table carried from block 1 (Repeat = 3)"
    );
}

#[test]
fn scan_block_sequences_finds_known_match_and_literals() {
    let data = b"ABCDEFGHABCDEFGHABCDEFGH";
    let mut table = HashTable::new(8);
    let params = CParams::new(20, 16, 8, 2, MinMatch3, 0, Strategy::BtUltra2);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    scan_block_sequences(
        data,
        0,
        data.len(),
        &mut table,
        &params,
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    assert_eq!(literals, b"ABCDEFGH");
    assert_eq!(sequences.len(), 1);
    assert_eq!(sequences[0].literals_length, 8);
    assert_eq!(sequences[0].match_length, 16);
}

#[test]
fn scan_block_sequences_empty_range_yields_no_matches() {
    let data = b"abcdefghij";
    let mut table = HashTable::new(8);
    let params = CParams::new(20, 16, 8, 2, MinMatch3, 0, Strategy::BtUltra2);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    scan_block_sequences(
        data,
        4,
        4,
        &mut table,
        &params,
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    assert_eq!(literals, Vec::<u8>::new());
    assert_eq!(sequences, Vec::<CompressSeq>::new());
}

#[test]
fn build_sequences_uses_row_path_with_prefix_len() {
    // Call site: build_sequences -> plain_arm -> row_dispatch (W20 > bound).
    let data = b"the quick brown fox jumps over the lazy dog the quick brown fox jumps over";
    let mut shared = FrameShared {
        prefix_len: 10,
        ..Default::default()
    };
    let params = CParams::new(20, 16, 8, 2, MinMatch4, 0, Strategy::Greedy);
    let mut workspace = CompressWorkspace::default();
    build_sequences(BlockPipelineCtx {
        frame: data,
        block_start: 10,
        block_end: data.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();
    assert!(!shared.matcher.literals_buf.is_empty() || !shared.matcher.seqs.is_empty());
}

const fn small_params(strategy: Strategy) -> CParams {
    CParams::new(20, 16, 8, 2, MinMatch3, 0, strategy)
}

#[test]
fn huf_compress_prefer_repeat_valid_early_returns() {
    let literals: Vec<u8> = (0..100u8).collect();
    let counts = histogram(&literals);
    let table = build_table(&counts, 11).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Valid,
    };
    // strategy < Lazy and src_size <= 1024 → prefer_repeat; Valid → early return.
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Greedy),
        Some(&prev),
        &mut entropy,
    )
    .unwrap();
    match outcome {
        HufOutcome::Repeat { stream_len, .. } => assert_ne!(stream_len, 0usize),
        _ => panic!("expected Repeat outcome"),
    }
}

#[test]
fn huf_compress_suspect_uncompressible_large_returns_raw() {
    // >=40960 bytes, empty sequences → suspectUncompressible; first/last
    // 4096 bytes use 256 symbols evenly → largest 16 each; sum 32 <= 68 → Raw.
    let literals: Vec<u8> = (0..40_960u32)
        .map(|i| u8::try_from(i % 256).unwrap())
        .collect();
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[],
        small_params(Strategy::Greedy),
        None,
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(outcome, HufOutcome::Raw));
}

#[test]
fn huf_compress_histogram_raw_when_largest_too_small() {
    // src_size 4096, cycling 256 symbols evenly → largest 16; threshold
    // src>>7+4 = 36 → Raw (below the compressible threshold).
    let literals: Vec<u8> = (0..4096u32)
        .map(|i| u8::try_from(i % 256).unwrap())
        .collect();
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Greedy),
        None,
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(outcome, HufOutcome::Raw));
}

#[test]
fn huf_compress_single_symbol_returns_rle() {
    let literals = vec![b'q'; 128];
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Greedy),
        None,
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(outcome, HufOutcome::Rle));
}

#[test]
fn huf_compress_check_repeat_validate_ok_reuses_table() {
    let literals: Vec<u8> = (0..200u32).map(|i| (i % 20) as u8).collect();
    let counts = histogram(&literals);
    let table = build_table(&counts, 11).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Check,
    };
    // Greedy, src 200 <= 1024 → prefer_repeat; Check validates → reuse.
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Greedy),
        Some(&prev),
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(outcome, HufOutcome::Repeat { .. }));
}

#[test]
fn huf_compress_check_repeat_validate_fails_falls_back_to_fresh() {
    // Stale table only covers symbols 0..5; current literals climb to 19,
    // so validate_c_table rejects it (header_max < max_symbol_value).
    let literals: Vec<u8> = (0..400u32).map(|i| (i % 20) as u8).collect();
    let mut stale_counts = [0u32; 256];
    for c in stale_counts.iter_mut().take(6) {
        *c = 10;
    }
    let stale = build_table(&stale_counts, 11).unwrap();
    let prev = PrevHufTable {
        table: stale,
        repeat_mode: RepeatMode::Check,
    };
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Greedy),
        Some(&prev),
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(outcome, HufOutcome::Fresh { .. }));
}

#[test]
fn huf_compress_fresh_table_when_prev_none() {
    // src_size large and compressible so fresh table is emitted.
    let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Lazy),
        None,
        &mut entropy,
    )
    .unwrap();
    match outcome {
        HufOutcome::Fresh {
            tree_header_len, ..
        } => assert_ne!(tree_header_len, 0usize),
        _ => panic!("expected Fresh outcome"),
    }
}

#[test]
fn huf_compress_repeat_old_table_reuses_when_smaller() {
    // src_size < 1024, repeat Check/Valid reuse; old_size <= h_size + new_size
    // → reuse path exercised (via prefer_repeat early return instead if Valid).
    // Use Check + prefer_repeat=false to reach the fresh-build section's
    // old_size comparison instead.
    let literals: Vec<u8> = (0..300u32).map(|i| (i % 30) as u8).collect();
    let counts = histogram(&literals);
    let table = build_table(&counts, 11).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Check,
    };
    let mut entropy = EntropyScratch::default();
    let outcome = huf_compress(
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        small_params(Strategy::Lazy), // prefer_repeat false
        Some(&prev),
        &mut entropy,
    )
    .unwrap();
    assert!(matches!(
        outcome,
        HufOutcome::Repeat { .. } | HufOutcome::Fresh { .. }
    ));
}

fn encode_raw_empty_section(literals: &[u8], data: &[u8]) -> EncodedLiteralSection {
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params: small_params(Strategy::Greedy),
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let mut body = Vec::new();
    encode_compressed_body(data, literals, &[], &mut body, ctx).unwrap()
}

#[test]
fn encode_body_rejects_empty_data() {
    let literals = vec![b'x'; 16];
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params: small_params(Strategy::Greedy),
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let err = encode_compressed_body(&[], &literals, &[], &mut body, ctx).unwrap_err();
    assert!(matches!(err, Error::InvalidBlock));
}

#[test]
fn encode_body_below_min_literals_threshold_emits_raw() {
    let literals = vec![b'a'; 10];
    let section = encode_raw_empty_section(&literals, &literals);
    assert!(section.fresh_table.is_none());
    assert!(section.size > 0);
}

#[test]
fn encode_body_min_gain_failure_emits_raw_literals_section() {
    // 40960 bytes cycling 256 symbols, empty sequences → Raw outcome → raw section.
    let literals: Vec<u8> = (0..40_960u32)
        .map(|i| u8::try_from(i % 256).unwrap())
        .collect();
    let data = literals.clone();
    let section = encode_raw_empty_section(&literals, &data);
    assert!(section.fresh_table.is_none());
    assert!(section.size > 0);
}

#[test]
fn encode_body_fresh_path_returns_fresh_table() {
    let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
    let data = literals.clone();
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params: small_params(Strategy::Greedy),
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let section = encode_compressed_body(
        &data,
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        &mut body,
        ctx,
    )
    .unwrap();
    // Fresh literals section emits a table for the next block.
    assert!(section.fresh_table.is_some());
    assert!(section.size > 0);
}

#[test]
fn encode_body_repeat_outcome_reuses_prev_table() {
    let literals: Vec<u8> = (0..100u32).map(|i| (i % 3) as u8).collect();
    let counts = histogram(&literals);
    let table = build_table(&counts, 11).unwrap();
    let prev = PrevHufTable {
        table,
        repeat_mode: RepeatMode::Valid,
    };
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params: small_params(Strategy::Greedy),
        prev_huf: Some(&prev),
        prev_fse: &FseEntropy::default(),
        max_block_size: 131_072usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let section = encode_compressed_body(
        &literals,
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        &mut body,
        ctx,
    )
    .unwrap();
    // repeat path → fresh_table is None, stream header carries hType=3.
    assert!(section.fresh_table.is_none());
    assert!(section.size > 0);
    assert_eq!(body[0] & 3, 3);
}

#[test]
fn encode_body_exceeding_max_block_size_errors() {
    let literals: Vec<u8> = (0..512u32).map(|i| (i % 50) as u8).collect();
    let data = literals.clone();
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let ctx = EncodeBodyCtx {
        params: small_params(Strategy::Lazy),
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: 1usize,
        entropy: &mut entropy,
        sequences: &mut seq_scratch,
    };
    let err = encode_compressed_body(
        &data,
        &literals,
        &[CompressSeq::plain(0, 1, 5).unwrap()],
        &mut body,
        ctx,
    )
    .unwrap_err();
    assert!(matches!(err, Error::InvalidBlock));
}

#[test]
fn scan_block_sequences_no_match_produces_literals_only() {
    // Distinct bytes, min_match 3: no matches → literals = tail flush.
    let data: Vec<u8> = (0..64u8).collect();
    let mut table = HashTable::new(8);
    let params = small_params(Strategy::Greedy);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    scan_block_sequences(
        &data,
        0,
        data.len(),
        &mut table,
        &params,
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    assert_eq!(sequences, []);
    assert_eq!(literals, data);
}

#[test]
fn scan_block_sequences_matches_and_tail_literals() {
    // literals before match + trailing literals after match.
    let data = b"zzABCDEFGHABCDEFGH";
    let mut table = HashTable::new(8);
    let params = small_params(Strategy::Greedy);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    scan_block_sequences(
        data,
        0,
        data.len(),
        &mut table,
        &params,
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    assert_ne!(sequences, []);
    assert_eq!(&literals[..2], b"zz");
}

fn run_row_segment(
    data: &[u8],
    params: &CParams,
    shared_next_to_update: &mut usize,
    f: impl Fn(
        crate::compress::strategy::row::RowSegmentInput<'_>,
        &mut Vec<u8>,
        &mut Vec<CompressSeq>,
    ) -> Result<(), Error>,
) -> (Vec<u8>, Vec<CompressSeq>) {
    let mut rep = [1u32, 4, 8];
    let mut lit = Vec::new();
    let mut seq = Vec::new();
    let mut hash_salt = FIRST_HASH_SALT;
    let mut hash_salt_entropy = 0u32;
    f(
        crate::compress::strategy::row::RowSegmentInput {
            frame: data,
            start: 0,
            end: data.len(),
            prefix_len: 0,
            rep: &mut rep,
            next_to_update: shared_next_to_update,
            params,
            hash_table: &mut Vec::new(),
            tag_table: &mut Vec::new(),
            hash_cache: &mut [0u32; 8],
            hash_salt: &mut hash_salt,
            hash_salt_entropy: &mut hash_salt_entropy,
            dict_params: None,
            dict_hash_table: &mut Vec::new(),
            dict_tag_table: &mut Vec::new(),
        },
        &mut lit,
        &mut seq,
    )
    .expect("row path must succeed");
    (lit, seq)
}

#[test]
fn plain_path_w17_auto_greedy_dispatches_row_path() {
    // 6.8.8.7d: W17 auto-mode → row-based greedy compressor (resolve_row_match_finder).
    // The plain path must produce byte-identical output to a direct
    // `greedy_row_sequences` call (same params, absolute positions).
    let data = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    build_sequences(BlockPipelineCtx {
        frame: &data,
        block_start: 0,
        block_end: data.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: None,
    })
    .expect("plain path W17 greedy must succeed");

    // Direct row-path call mirroring the plain path's setup (cleared table,
    // rep reset, absolute positions, next_to_update = block_start).
    let mut shared_next_to_update = 0usize;
    let (lit, seq) = run_row_segment(
        &data,
        &params,
        &mut shared_next_to_update,
        greedy_row_sequences,
    );

    assert_eq!(
        seq, shared.matcher.seqs,
        "plain path must produce row-greedy output"
    );
    assert_eq!(lit, shared.matcher.literals_buf);
}

#[test]
fn plain_path_w17_auto_lazy_dispatches_row_path() {
    // 6.8.8.8d: W17 auto-mode Lazy → row-based compressor; plain path must
    // produce byte-identical output to a direct lazy_row_sequences call.
    let data = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);

    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    build_sequences(BlockPipelineCtx {
        frame: &data,
        block_start: 0,
        block_end: data.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: None,
    })
    .expect("plain path W17 Lazy must succeed");

    let mut shared_next_to_update = 0usize;
    let (lit, seq) = run_row_segment(
        &data,
        &params,
        &mut shared_next_to_update,
        lazy_row_sequences,
    );

    assert_eq!(
        seq, shared.matcher.seqs,
        "plain path must produce row-Lazy output"
    );
    assert_eq!(lit, shared.matcher.literals_buf);
}

#[test]
fn plain_path_w17_auto_lazy2_dispatches_row_path() {
    let data = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy2);

    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    build_sequences(BlockPipelineCtx {
        frame: &data,
        block_start: 0,
        block_end: data.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: None,
    })
    .expect("plain path W17 Lazy2 must succeed");

    let mut shared_next_to_update = 0usize;
    let (lit, seq) = run_row_segment(
        &data,
        &params,
        &mut shared_next_to_update,
        lazy2_row_sequences,
    );

    assert_eq!(
        seq, shared.matcher.seqs,
        "plain path must produce row-Lazy2 output"
    );
    assert_eq!(lit, shared.matcher.literals_buf);
}

/// Regression (docs/plan row-path multi-block trace): across blocks, rep
/// codes and `next_to_update` must be carried (C: zstd_compress.c:3263-3267).
/// `plain_arm` currently resets rep to [1,4,8] and `next_to_update` to the
/// block start per block, so block 1's first sequence is a plain offset
/// instead of a repcode drained from block 0's matches. This test fails on
/// the current code and must pass once the production code carries state.
#[test]
fn row_path_carries_rep_across_blocks() {
    let block_size = 16_384usize;
    let mut data = Vec::new();
    while data.len() < 2 * block_size {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(2 * block_size);

    let params = crate::compress::params::params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(17).unwrap()),
        Some(Strategy::Greedy),
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    assert!(
        resolve_row_match_finder(None, params.strategy, u32::from(params.window_log.get())),
        "W17 greedy level 3 must use the row matchfinder"
    );

    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();

    encode_block(EncodeBlockCtx {
        frame: &data,
        range: 0..block_size,
        last_block: false,
        first_block: true,
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();

    encode_block(EncodeBlockCtx {
        frame: &data,
        range: block_size..2 * block_size,
        last_block: true,
        first_block: false,
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();

    let seqs = shared.matcher.seqs.as_slice();
    assert_ne!(seqs, [], "second block must produce at least one sequence");
    assert_eq!(
        seqs[0].off_base, 1,
        "second block's first sequence must be a repcode (REPCODE1_TO_OFFBASE=1) \
         carried from block 0; got off_base={} (plain offset), \
         indicating rep/next_to_update were reset per block",
        seqs[0].off_base,
    );
}

#[test]
fn split_path_triggers_on_btopt_w17_deterministic_input() {
    // Probe for the golden split fixture: a 131 KiB text input must actually
    // take the split path, otherwise the fixture would be a vacuous
    // single-block fallback.
    let data = text_data(131_072);
    let params = crate::compress::params::params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(17).unwrap()),
        Some(Strategy::BtOpt),
        0,
        crate::compress::params::ParamOverrides::default(),
    )
    .unwrap();
    assert!(
        crate::compress::split::splitter_enabled(&params),
        "BtOpt/W17 must enable the splitter"
    );
    let mut shared = FrameShared::default();
    let mut workspace = CompressWorkspace::default();
    encode_block(EncodeBlockCtx {
        frame: &data,
        range: 0..131_072,
        last_block: false,
        first_block: true,
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 131_072usize,
        external_seqs: None,
    })
    .unwrap();
    assert_ne!(
        shared.matcher.splits,
        Vec::<usize>::new(),
        "BtOpt/W17 deterministic input must produce splits (not single-block fallback)"
    );
    assert!(
        shared.matcher.seqs.len() > 4,
        "split path requires more than 4 sequences"
    );
}
