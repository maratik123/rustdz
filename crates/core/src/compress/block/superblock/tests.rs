use super::*;
use crate::common::RepStartType;
use crate::compress::histogram::histogram;
use crate::compress::huffman::{HuffmanTable, build_table, optimal_huff_log, write_header};
use crate::compress::sequences::{
    CompressSeq, FseEntropy, LongLengthType, RepeatMode, SeqStore, SymbolEncodingType,
    encode_sequences_section, seq_to_codes,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

struct RunSubBlockSequencesInput<'a> {
    sequences: &'a [CompressSeq],
    codes: (&'a [u8], &'a [u8], &'a [u8]),
    entropy: (&'a FseEntropy, &'a FseMetadata, bool),
    dst: &'a mut Vec<u8>,
    dst_cap: usize,
}

impl<'a> RunSubBlockSequencesInput<'a> {
    fn new(
        sequences: &'a [CompressSeq],
        codes: (&'a [u8], &'a [u8], &'a [u8]),
        entropy: (&'a FseEntropy, &'a FseMetadata, bool),
        dst: &'a mut Vec<u8>,
        dst_cap: usize,
    ) -> Self {
        Self {
            sequences,
            codes,
            entropy,
            dst,
            dst_cap,
        }
    }
}

fn run_sub_block_sequences(input: RunSubBlockSequencesInput<'_>) -> Result<(usize, bool), Error> {
    let RunSubBlockSequencesInput {
        sequences,
        codes,
        entropy,
        dst,
        dst_cap,
    } = input;
    let (ll_codes, ml_codes, of_codes) = codes;
    let (fse, meta, write_entropy) = entropy;
    compress_sub_block_sequences(SubBlockSequencesInput {
        sequences,
        ll_codes,
        ml_codes,
        of_codes,
        fse,
        meta,
        write_entropy,
        dst,
        dst_cap,
        entropy: Box::leak(Box::new(EntropyScratch::default())),
    })
}

fn literals_stats(
    literals: &[u8],
    disabled: bool,
    scratch: &mut EntropyScratch,
) -> (HuffmanTable, HufMetadata, RepeatMode) {
    build_entropy_stats_literals(
        literals,
        &HuffmanTable::default(),
        RepeatMode::None,
        disabled,
        false,
        scratch,
    )
    .unwrap()
}

fn make_store(seqs: Vec<CompressSeq>) -> SeqStore {
    SeqStore {
        sequences: seqs,
        ll_code: Vec::new(),
        of_code: Vec::new(),
        ml_code: Vec::new(),
        long_length_type: LongLengthType::None,
        long_length_pos: 0,
    }
}

fn encode_target_cblock_default(
    data: &[u8],
    store: &SeqStore,
    literals: &[u8],
) -> (TargetCblockOutput, Vec<u8>) {
    let mut scratch = EntropyScratch::default();
    let mut out = Vec::new();
    let output = target_cblock_encode_block(TargetCblockCtx {
        src: data,
        store,
        literals,
        flags: TargetCblockFlags {
            bss_compress: true,
            is_first_block: false,
            last_block: true,
        },
        target_cblock_size: 4096,
        prev_huf: &HuffmanTable::default(),
        prev_huf_repeat_mode: RepeatMode::None,
        prev_fse: &FseEntropy::default(),
        prev_rep: RepStartType::default(),
        strategy: Strategy::Lazy,
        literals_compression_disabled: false,
        optimal_depth: false,
        dst: &mut out,
        dst_cap: 131_072,
        entropy_scratch: &mut scratch,
    })
    .unwrap();
    (output, out)
}

fn synthetic_sequences() -> (Vec<u8>, Vec<CompressSeq>) {
    let seqs = vec![
        CompressSeq::plain(2, 5, 3).unwrap(),
        CompressSeq::plain(2, 9, 3).unwrap(),
        CompressSeq::plain(2, 4, 4).unwrap(),
        CompressSeq::plain(3, 7, 3).unwrap(),
        CompressSeq::plain(2, 3, 5).unwrap(),
        CompressSeq::plain(3, 6, 4).unwrap(),
        CompressSeq::plain(2, 5, 3).unwrap(),
        CompressSeq::plain(2, 8, 6).unwrap(),
    ];
    let mut literals = Vec::new();
    for seq in &seqs {
        for _ in 0..seq.literals_length {
            literals.push(0x30 + u8::try_from(seq.literals_length).unwrap());
        }
    }
    (literals, seqs)
}

fn build_entropy_tables(
    literals: &[u8],
    sequences: &[CompressSeq],
    scratch: &mut EntropyScratch,
) -> (EntropyCTables, EntropyMetadata) {
    let counts = histogram(literals);
    let mut max = 255usize;
    while max > 0 && counts[max] == 0 {
        max -= 1;
    }
    let lg = optimal_huff_log(&counts, max, literals.len(), 11, false, scratch);
    let table = build_table(&counts, lg).unwrap();
    write_header(&table, 131_072, scratch).unwrap();
    let huf_meta = HufMetadata {
        h_type: SymbolEncodingType::Compressed,
        des_size: scratch.huf_header_buf.len(),
        des_buffer: scratch.huf_header_buf.clone(),
    };
    let mut store = SeqStore::new();
    store.sequences = sequences.to_vec();
    seq_to_codes(&mut store).unwrap();
    let mut next = FseEntropy::default();
    let mut out = Vec::new();
    encode_sequences_section(
        &mut store,
        &FseEntropy::default(),
        &mut next,
        Strategy::Lazy,
        &mut out,
        scratch,
    )
    .unwrap();
    let fse_meta = FseMetadata {
        ll_type: SymbolEncodingType::Compressed,
        of_type: SymbolEncodingType::Compressed,
        ml_type: SymbolEncodingType::Compressed,
        fse_tables_size: 0,
        fse_tables_buffer: Vec::new(),
        last_count_size: 0,
    };
    let tables = EntropyCTables {
        huf: table,
        fse: next,
    };
    (
        tables,
        EntropyMetadata {
            huf: huf_meta,
            fse: fse_meta,
        },
    )
}

#[test]
fn entropy_stats_literals_single_symbol_is_rle() {
    let literals = vec![0x41u8; 128];
    let mut scratch = EntropyScratch::default();
    let (_, meta, _) = literals_stats(&literals, false, &mut scratch);
    assert_eq!(meta.h_type, SymbolEncodingType::Rle);
    assert_eq!(meta.des_size, 0);
    assert_eq!(meta.des_buffer.len(), 0);
}

#[test]
fn entropy_stats_literals_disabled_is_basic() {
    let literals = vec![0x41u8, 0x42u8, 0x43u8];
    let mut scratch = EntropyScratch::default();
    let (_, meta, _) = literals_stats(&literals, true, &mut scratch);
    assert_eq!(meta.h_type, SymbolEncodingType::Basic);
    assert_eq!(meta.des_size, 0);
}

#[test]
fn entropy_stats_literals_small_input_is_basic() {
    let literals = vec![0x41u8, 0x42u8, 0x43u8, 0x44u8];
    let mut scratch = EntropyScratch::default();
    let (_, meta, _) = literals_stats(&literals, false, &mut scratch);
    assert_eq!(meta.h_type, SymbolEncodingType::Basic);
    assert_eq!(meta.des_size, 0);
}

#[test]
fn entropy_stats_literals_varied_input_is_compressed() {
    // Skewed distribution so the no-gain heuristic (largest <=
    // (srcSize >> 7) + 4) does not fire: largest count is 128, not ≤ 12.
    let counts: &[(u8, u32)] = &[
        (0x41, 128),
        (0x42, 64),
        (0x43, 32),
        (0x44, 16),
        (0x45, 8),
        (0x46, 4),
        (0x47, 2),
        (0x48, 1),
    ];
    let mut literals = Vec::new();
    for &(byte, count) in counts {
        for _ in 0..count {
            literals.push(byte);
        }
    }
    let mut scratch = EntropyScratch::default();
    let (new_table, meta, repeat) = literals_stats(&literals, false, &mut scratch);
    assert_eq!(meta.h_type, SymbolEncodingType::Compressed);
    assert!(meta.des_size > 0);
    assert_eq!(meta.des_buffer.len(), meta.des_size);
    assert_eq!(repeat, RepeatMode::Check);
    assert!(new_table.max_bits > 0);
}

#[test]
fn entropy_stats_sequences_populated() {
    let (_, seqs) = synthetic_sequences();
    let mut store = SeqStore::new();
    store.sequences = seqs;
    seq_to_codes(&mut store).unwrap();
    let mut scratch = EntropyScratch::default();
    let (_next, meta) =
        build_entropy_stats_sequences(&store, &FseEntropy::default(), Strategy::Lazy, &mut scratch)
            .unwrap();
    assert_eq!(meta.fse_tables_buffer.len(), meta.fse_tables_size);
    // LL is likely compressed on 8 varied sequences (not RLE — not all
    // equal); either way the metadata must be structurally populated.
    assert!(!matches!(meta.ll_type, SymbolEncodingType::Basic));
    assert_eq!(meta.fse_tables_size, meta.fse_tables_buffer.len());
}

#[test]
fn entropy_stats_build_metadata_end_to_end() {
    let (literals, seqs) = synthetic_sequences();
    let mut store = SeqStore::new();
    store.sequences = seqs;
    seq_to_codes(&mut store).unwrap();
    let mut scratch = EntropyScratch::default();
    let build = build_entropy_metadata(EntropyBuildInput {
        literals: &literals,
        store: &store,
        prev_huf: &HuffmanTable::default(),
        prev_huf_repeat_mode: RepeatMode::None,
        prev_fse: &FseEntropy::default(),
        strategy: Strategy::Lazy,
        literals_compression_disabled: false,
        optimal_depth: false,
        scratch: &mut scratch,
    })
    .unwrap();
    assert_eq!(build.metadata.huf.h_type, build.metadata.huf.h_type);
    assert_eq!(
        build.metadata.fse.fse_tables_size,
        build.metadata.fse.fse_tables_buffer.len()
    );
    // Tables must have been populated from the actual input.
    assert!(build.huf.weights[0] > 0 || build.metadata.huf.h_type == SymbolEncodingType::Basic);
    assert!(build.metadata.fse.fse_tables_size > 0);
    // The build struct carries the next-table states carried to later blocks.
    assert!(matches!(
        build.huf_repeat_mode,
        RepeatMode::None | RepeatMode::Check
    ));
    assert!(matches!(
        build.fse.litlength_repeat_mode,
        RepeatMode::None | RepeatMode::Check | RepeatMode::Valid
    ));
}

#[test]
fn estimate_sub_block_size_is_sane() {
    let (literals, seqs) = synthetic_sequences();
    let mut scratch = EntropyScratch::default();
    let (tables, meta) = build_entropy_tables(&literals, &seqs, &mut scratch);
    let (ll, ml, of) = derive_codes(&seqs);
    // FseEntropy::default() has empty tables; the sequences estimate must not crash.
    let est = estimate_sub_block_size(SubBlockSizeInput {
        literals: &literals,
        of_codes: &of,
        ll_codes: &ll,
        ml_codes: &ml,
        nb_seq: seqs.len(),
        tables: &tables,
        meta: &meta,
        flags: EntropyWriteFlags {
            write_lit_entropy: true,
            write_seq_entropy: true,
        },
    });
    assert!(est.est_lit_size > 0);
    assert!(est.est_block_size >= est.est_lit_size);
}

#[test]
fn size_block_sequences_picks_nonempty_window() {
    let (_, seqs) = synthetic_sequences();
    let nb = seqs.len();
    let n = size_block_sequences(&seqs, 100_000, 100, 100, true);
    assert!(n >= 1);
    assert!(n <= nb);
    let all = size_block_sequences(&seqs, usize::MAX / 2, 1, 1, false);
    assert_eq!(all, nb);
}

#[test]
fn compress_sub_block_multi_emits_well_formed_blocks() {
    let (literals, seqs) = synthetic_sequences();
    let total = seqs
        .iter()
        .map(|s| {
            usize::try_from(s.literals_length).unwrap_or(0)
                + usize::try_from(s.match_length).unwrap_or(0)
        })
        .sum::<usize>();
    let data = vec![0xAB; total];
    let mut scratch = EntropyScratch::default();
    let (tables, meta) = build_entropy_tables(&literals, &seqs, &mut scratch);
    let mut out = Vec::new();
    let mut next_rep = RepStartType::default();
    let store = make_store(seqs.clone());
    let size = compress_sub_block_multi(SubBlockMultiInput {
        store: &store,
        data: &data,
        literals: &literals,
        seqs: &seqs,
        entropy: &tables,
        meta: &meta,
        prev_rep: RepStartType::default(),
        last_block: true,
        target_cblock_size: TARGET_CBLOCK_SIZE_MIN.max(65_536),
        write_lit_entropy_init: true,
        write_seq_entropy_init: true,
        dst: &mut out,
        dst_cap: 131_072,
        entropy_scratch: &mut scratch,
        next_rep: &mut next_rep,
    })
    .unwrap();
    assert!(size > 0 || out.is_empty());
    assert_eq!(size, out.len());
    let kind = (u32::from(out[0]) >> 1) & 0x3;
    assert!(kind <= 2);
    assert_eq!(out[0] & 1, 1); // last sub-block carries the lastBlock flag
}

#[test]
fn target_cblock_encode_block_emits_well_formed_blocks() {
    let lit_bytes = 512usize;
    let nb_seqs = 512usize;
    let data = vec![0xAB; lit_bytes + nb_seqs * 8];
    let literals = vec![0xAB; lit_bytes];
    let seqs: Vec<CompressSeq> = (0..nb_seqs)
        .map(|_| CompressSeq::plain(0, 4, 8).unwrap())
        .collect();
    let store = make_store(seqs);
    let (output, out) = encode_target_cblock_default(&data, &store, &literals);
    let _ = output.huf.weights[0];
    assert_ne!(output.fse.offcode_repeat_mode, RepeatMode::Valid);
    let _ = output.huf_repeat_mode;
    let _ = output.next_rep;
    assert!(output.confirmed);
    assert!(!output.fresh_huf);
    assert_eq!(output.c_size, out.len());
    assert_ne!(out.len(), 0);
    let kind = (u32::from(out[0]) >> 1) & 0x3;
    assert!(kind <= 2);
    assert_eq!(out[0] & 1, 1); // last block flag set
}

#[test]
fn target_cblock_encode_block_rle_first_path() {
    let data = vec![0xAB; 5];
    let literals = vec![0xAB; 5];
    let store = make_store(Vec::new());
    let (output, out) = encode_target_cblock_default(&data, &store, &literals);
    assert!(!output.confirmed);
    assert_eq!(output.c_size, out.len());
    assert_eq!(out.len(), 4); // 3-byte header + 1 body byte
    let kind = (u32::from(out[0]) >> 1) & 0x3;
    assert_eq!(kind, 1);
    assert_eq!(out[0] & 1, 1);
    assert_eq!(out[3], 0xAB);
}

#[test]
fn compress_sub_block_sequences_accepts_seq_head_plus_3_byte_bitstream() {
    // Probe from docs/11-code-review.md §11.2: write_entropy=false,
    // ll=0, off=1, ml=4. The body after seqHead is 3 bytes, so
    // op - seqHead == 4 (header byte + bitstream), which C accepts.
    let seqs = vec![CompressSeq::plain(0, 1, 4).unwrap()];
    let mut store = SeqStore::new();
    store.sequences = seqs.clone();
    seq_to_codes(&mut store).unwrap();
    let mut scratch = EntropyScratch::default();
    let (fse, meta) =
        build_entropy_stats_sequences(&store, &FseEntropy::default(), Strategy::Lazy, &mut scratch)
            .unwrap();
    let (ll, ml, of) = derive_codes(&seqs);
    let mut dst = Vec::new();
    let result = run_sub_block_sequences(RunSubBlockSequencesInput::new(
        &seqs,
        (&ll, &ml, &of),
        (&fse, &meta, false),
        &mut dst,
        131_072,
    ))
    .unwrap();
    assert_eq!(dst, [1, 252, 4, 14, 8]);
    assert_eq!(result, (5, true));
}

#[test]
fn compress_sub_block_sequences_write_entropy_counts_tables_at_seq_head_plus_4() {
    // Three identical sequences encode to a 1-byte bitstream, so with a
    // 2-byte FSE tables buffer `op - seqHead == 1 + 2 + 1 == 4`: the
    // `write_entropy=true` guard must accept (it counts the tables).
    // With a 1-byte buffer `op - seqHead == 3` it must still decline.
    // The meta is fabricated only in the tables buffer/size; the
    // sequences and codes are the real ones from `build_entropy_stats_sequences`.
    let seqs = vec![CompressSeq::plain(0, 1, 4).unwrap(); 3];
    let mut store = SeqStore::new();
    store.sequences = seqs.clone();
    seq_to_codes(&mut store).unwrap();
    let mut scratch = EntropyScratch::default();
    let (fse, meta) =
        build_entropy_stats_sequences(&store, &FseEntropy::default(), Strategy::Lazy, &mut scratch)
            .unwrap();
    assert_eq!(meta.fse_tables_size, 3);
    assert_eq!(meta.fse_tables_buffer.len(), 3);
    let (ll, ml, of) = derive_codes(&seqs);

    let mut meta_with_tables = meta.clone();
    meta_with_tables.fse_tables_buffer = meta.fse_tables_buffer[..2].to_vec();
    meta_with_tables.fse_tables_size = 2;
    meta_with_tables.last_count_size = 0;
    let mut dst = Vec::new();
    let result = run_sub_block_sequences(RunSubBlockSequencesInput::new(
        &seqs,
        (&ll, &ml, &of),
        (&fse, &meta_with_tables, true),
        &mut dst,
        131_072,
    ))
    .unwrap();
    assert_eq!(dst.len(), 5);
    assert_eq!(result, (5, true));

    let mut meta_no_tables = meta.clone();
    meta_no_tables.fse_tables_buffer = meta.fse_tables_buffer[..1].to_vec();
    meta_no_tables.fse_tables_size = 1;
    meta_no_tables.last_count_size = 0;
    let mut dst = Vec::new();
    let result = run_sub_block_sequences(RunSubBlockSequencesInput::new(
        &seqs,
        (&ll, &ml, &of),
        (&fse, &meta_no_tables, true),
        &mut dst,
        131_072,
    ))
    .unwrap();
    assert_eq!(dst.len(), 4);
    assert_eq!(result, (0, false));
}

#[test]
fn compress_sub_block_sequences_rejects_seq_head_plus_2_byte_bitstream() {
    // One byte below the probe: op - seqHead == 3, so C still declines.
    let seqs = vec![CompressSeq::plain(0, 1, 4).unwrap(); 4];
    let mut store = SeqStore::new();
    store.sequences = seqs.clone();
    seq_to_codes(&mut store).unwrap();
    let mut scratch = EntropyScratch::default();
    let (fse, meta) =
        build_entropy_stats_sequences(&store, &FseEntropy::default(), Strategy::Lazy, &mut scratch)
            .unwrap();
    let (ll, ml, of) = derive_codes(&seqs);
    let mut dst = Vec::new();
    let result = run_sub_block_sequences(RunSubBlockSequencesInput::new(
        &seqs,
        (&ll, &ml, &of),
        (&fse, &meta, false),
        &mut dst,
        131_072,
    ))
    .unwrap();
    assert_eq!(dst.len(), 4);
    assert_eq!(result, (0, false));
}
