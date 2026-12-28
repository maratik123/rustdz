use super::*;
use crate::compress::consts::{LL_FSE_LOG, MAXLL, MAXML};
use crate::compress::fse::CTable;
use crate::decompress::sequences::LL_DEFAULT_NORM;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

fn seq(literals: u32, off_base: u32, match_len: u32) -> CompressSeq {
    CompressSeq {
        literals_length: literals,
        off_base,
        match_length: match_len,
    }
}

fn store(
    seqs: Vec<CompressSeq>,
    ll: Vec<u8>,
    of: Vec<u8>,
    ml: Vec<u8>,
    lt: LongLengthType,
    pos: usize,
) -> SeqStore {
    SeqStore {
        sequences: seqs,
        ll_code: ll,
        of_code: of,
        ml_code: ml,
        long_length_type: lt,
        long_length_pos: pos,
    }
}

#[test]
fn seq_to_codes_resizes_code_vecs_when_mismatched() {
    let mut s = store(
        vec![seq(0, 5, 3), seq(1, 6, 4)],
        vec![],
        vec![],
        vec![],
        LongLengthType::None,
        0,
    );
    seq_to_codes(&mut s).expect("codes");
    assert_eq!(s.ll_code.len(), 2);
    assert_eq!(s.of_code.len(), 2);
    assert_eq!(s.ml_code.len(), 2);
    assert_eq!(s.ll_code[0], llcode(0));
    assert_eq!(s.of_code[0], ofcode(5));
    assert_eq!(s.ml_code[0], mlcode(0));
}

#[test]
fn seq_to_codes_keeps_capacity_across_mismatches() {
    let mut s = store(
        vec![seq(0, 5, 3)],
        vec![0],
        vec![0],
        vec![0],
        LongLengthType::None,
        0,
    );
    seq_to_codes(&mut s).expect("codes");
    assert_eq!(s.ll_code.len(), 1);
    assert_eq!(s.ml_code[0], mlcode(0));
}

#[test]
fn seq_to_codes_long_literal_length_overwrite() {
    let mut s = store(
        vec![seq(0, 5, 3)],
        vec![0],
        vec![0],
        vec![0],
        LongLengthType::LiteralLength,
        0,
    );
    seq_to_codes(&mut s).expect("codes");
    assert_eq!(s.ll_code[0], u8::try_from(MAXLL).unwrap());
}

#[test]
fn seq_to_codes_long_match_length_overwrite() {
    let mut s = store(
        vec![seq(0, 5, 3)],
        vec![0],
        vec![0],
        vec![0],
        LongLengthType::MatchLength,
        0,
    );
    seq_to_codes(&mut s).expect("codes");
    assert_eq!(s.ml_code[0], u8::try_from(MAXML).unwrap());
}

#[test]
fn build_table_basic_success() {
    let count = vec![2u32, 1u32];
    let ctx = EntropyContext {
        count: &count,
        max: 1,
        nb_seq: 3,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let size = build_table(
        &ctx,
        SymbolEncodingType::Basic,
        &[0u8, 1],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect("basic table");
    assert_eq!(size, 0);
    assert_eq!(scratch.huf_header_buf, []);
    assert!(next.max_symbol_value <= 35);
}

#[test]
fn build_table_rle_success() {
    let count = vec![5u32];
    let ctx = EntropyContext {
        count: &count,
        max: 0,
        nb_seq: 5,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let size = build_table(
        &ctx,
        SymbolEncodingType::Rle,
        &[7u8],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect("rle table");
    assert_eq!(size, 1);
    assert_eq!(scratch.huf_header_buf, vec![7u8]);
}

#[test]
fn build_table_rle_empty_code_table_fails() {
    let count = vec![5u32];
    let ctx = EntropyContext {
        count: &count,
        max: 0,
        nb_seq: 5,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let err = build_table(
        &ctx,
        SymbolEncodingType::Rle,
        &[],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect_err("empty code table");
    assert!(matches!(err, Error::InvalidBlock));
}

#[test]
fn build_table_repeat_clones_prev() {
    let prev = CTable {
        table_log: 5,
        max_symbol_value: 10,
        state_table: vec![1u16, 2, 3],
        ..Default::default()
    };
    let count = vec![3u32, 1u32];
    let ctx = EntropyContext {
        count: &count,
        max: 1,
        nb_seq: 4,
        fse_log: LL_FSE_LOG,
        prev_ctable: &prev,
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let size = build_table(
        &ctx,
        SymbolEncodingType::Repeat,
        &[0u8, 1],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect("repeat table");
    assert_eq!(size, 0);
    assert_eq!(scratch.huf_header_buf, []);
    assert_eq!(next.table_log, 5);
    assert_eq!(next.max_symbol_value, 10);
}

#[test]
fn build_table_compressed_zero_nb_seq_fails() {
    let count = vec![0u32];
    let ctx = EntropyContext {
        count: &count,
        max: 0,
        nb_seq: 0,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let err = build_table(
        &ctx,
        SymbolEncodingType::Compressed,
        &[],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect_err("zero nb_seq");
    assert!(matches!(err, Error::InvalidBlock));
}

#[test]
fn build_table_compressed_fails_when_nb_seq_1_lt_2() {
    // count[last_code] > 1 triggers decrement, leaving nb_seq_1 = 1
    let count = vec![5u32, 2u32];
    let ctx = EntropyContext {
        count: &count,
        max: 1,
        nb_seq: 2,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let err = build_table(
        &ctx,
        SymbolEncodingType::Compressed,
        &[0u8, 1],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect_err("nb_seq_1 < 2");
    assert!(matches!(err, Error::InvalidHuffmanTable));
}

#[test]
fn build_table_compressed_success() {
    // nb_seq = 3, last code = 1 with count 2 -> decrement to 1, nb_seq_1 = 2
    // count_work sums to nb_seq_1 after the decrement of the last code
    let count = vec![1u32, 2u32];
    let ctx = EntropyContext {
        count: &count,
        max: 1,
        nb_seq: 3,
        fse_log: LL_FSE_LOG,
        prev_ctable: &CTable::default(),
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
    };
    let mut next = CTable::default();
    let mut scratch = EntropyScratch::default();
    let size = build_table(
        &ctx,
        SymbolEncodingType::Compressed,
        &[0u8, 1, 1],
        MAXLL,
        &mut next,
        &mut scratch,
    )
    .expect("compressed table");
    assert!(size > 0);
    assert_eq!(scratch.huf_header_buf.len(), size);
}

#[test]
fn encode_sequences_section_last_count_guard_returns_zero() {
    // C `ZSTD_entropyCompressSeqStore_internal` (zstd_compress.c:2960):
    // `lastCountSize && lastCountSize + bitstreamSize < 4` returns 0
    // (decline, caller emits a raw block). Here LL/ML are RLE, OF is
    // Compressed with a 2-byte NCount header and a 1-byte bitstream
    // (nb_seq=4, OF codes 0,0,0,1, Lazy): sum 3 < 4.
    let mut s = SeqStore::new();
    s.sequences = vec![seq(0, 1, 3), seq(0, 1, 3), seq(0, 1, 3), seq(0, 2, 3)];
    let mut next = FseEntropy::default();
    let mut out = Vec::new();
    let mut scratch = EntropyScratch::default();
    let (written, last_count_size) = encode_sequences_section(
        &mut s,
        &FseEntropy::default(),
        &mut next,
        Strategy::Lazy,
        &mut out,
        &mut scratch,
    )
    .expect("sequences section must encode");
    assert_eq!(written, 0);
    assert_eq!(last_count_size, 2);
}
