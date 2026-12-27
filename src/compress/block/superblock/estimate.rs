//! Size/space estimation helpers for super-blocks.

use super::entropy::{EntropyCTables, EntropyMetadata, FseMetadata, HufMetadata};
use crate::compress::consts::{MAXLL, MAXML, MAXOF};
use crate::compress::histogram::histogram;
use crate::compress::huffman::{HuffmanTable, estimate_compressed_size};
use crate::compress::sequences::{
    CompressSeq, FseEntropy, LL_DEFAULT_LOG, LongLengthType, ML_DEFAULT_LOG, OF_DEFAULT_LOG,
    SeqStore, SymbolEncodingType, count_codes, cross_entropy_cost, fse_bit_cost,
};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_DEFAULT_NORM,
};

pub(crate) const BYTESCALE: usize = 256;
const DEFAULT_MAX_OF: usize = 28;

// Mirrors C `EstimatedBlockSize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EstimatedBlockSize {
    pub est_lit_size: usize,
    pub est_block_size: usize,
}

// Per-section estimate inputs for `ZSTD_estimateSubBlockSize_symbolType`.
#[derive(Copy, Clone)]
struct SymbolEstimateInput<'a> {
    h_type: SymbolEncodingType,
    codes: &'a [u8],
    max_code: usize,
    default_norm: &'a [i16],
    default_log: u32,
    default_max: usize,
    ct: &'a crate::compress::fse::CTable,
    additional_bits: Option<&'a [u8]>,
    nb_seq: usize,
}

// Mirrors C `ZSTD_estimateSubBlockSize_symbolType`.
fn estimate_symbol_type(input: SymbolEstimateInput<'_>) -> usize {
    let SymbolEstimateInput {
        h_type,
        codes,
        max_code,
        default_norm,
        default_log,
        default_max,
        ct,
        additional_bits,
        nb_seq,
    } = input;
    let (counts, max, _) = count_codes(codes, max_code).unwrap_or(([0u32; 256], 0, 0));
    let mut bits: u64 = match h_type {
        SymbolEncodingType::Basic => {
            if max <= default_max {
                cross_entropy_cost(default_norm, default_log, &counts, max) as u64
            } else {
                return nb_seq * 10;
            }
        }
        SymbolEncodingType::Rle => 0,
        SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
            match fse_bit_cost(ct, &counts, max) {
                Ok(v) => v as u64,
                Err(_) => return nb_seq * 10,
            }
        }
    };
    for &c in codes {
        let add = match additional_bits {
            Some(ab) => ab.get(c as usize).copied().unwrap_or(0),
            None => c, // the offset code is the number of additional bits itself
        };
        bits += u64::from(add);
    }
    (bits / 8) as usize
}

// Mirrors C `ZSTD_estimateSubBlockSize_literal`.
pub(crate) fn estimate_sub_block_size_literal(
    literals: &[u8],
    huf: &HuffmanTable,
    meta: &HufMetadata,
    write_entropy: bool,
) -> usize {
    let lit_size = literals.len();
    match meta.h_type {
        SymbolEncodingType::Basic => lit_size,
        SymbolEncodingType::Rle => 1,
        SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
            let counts = histogram(literals);
            let mut max = 255usize;
            while max > 0 && counts[max] == 0 {
                max -= 1;
            }
            let mut est = estimate_compressed_size(huf, &counts, max);
            if write_entropy {
                est += meta.des_size;
            }
            est + 3
        }
    }
}

// Mirrors C `ZSTD_estimateSubBlockSize_sequences`.
pub(crate) fn estimate_sub_block_size_sequences(
    of_codes: &[u8],
    ll_codes: &[u8],
    ml_codes: &[u8],
    nb_seq: usize,
    fse: &FseEntropy,
    meta: &FseMetadata,
    write_entropy: bool,
) -> usize {
    if nb_seq == 0 {
        return 3;
    }
    let mut est = 0usize;
    est += estimate_symbol_type(SymbolEstimateInput {
        h_type: meta.of_type,
        codes: of_codes,
        max_code: MAXOF,
        default_norm: OF_DEFAULT_NORM,
        default_log: OF_DEFAULT_LOG,
        default_max: DEFAULT_MAX_OF,
        ct: &fse.offcode_c_table,
        additional_bits: None,
        nb_seq,
    });
    est += estimate_symbol_type(SymbolEstimateInput {
        h_type: meta.ll_type,
        codes: ll_codes,
        max_code: MAXLL,
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
        default_max: MAXLL,
        ct: &fse.litlength_c_table,
        additional_bits: Some(LL_BITS),
        nb_seq,
    });
    est += estimate_symbol_type(SymbolEstimateInput {
        h_type: meta.ml_type,
        codes: ml_codes,
        max_code: MAXML,
        default_norm: ML_DEFAULT_NORM,
        default_log: ML_DEFAULT_LOG,
        default_max: MAXML,
        ct: &fse.matchlength_c_table,
        additional_bits: Some(ML_BITS),
        nb_seq,
    });
    if write_entropy {
        est += meta.fse_tables_size;
    }
    est + 3
}

// Entropy-write flags for one sub-block estimate (`write_lit_entropy` /
// `write_seq_entropy` mirror C's two booleans).
#[derive(Clone, Copy)]
pub(crate) struct EntropyWriteFlags {
    pub write_lit_entropy: bool,
    pub write_seq_entropy: bool,
}

/// Inputs for `ZSTD_estimateSubBlockSize` (codes grouped with the tables).
#[derive(Copy, Clone)]
pub(crate) struct SubBlockSizeInput<'a> {
    pub literals: &'a [u8],
    pub of_codes: &'a [u8],
    pub ll_codes: &'a [u8],
    pub ml_codes: &'a [u8],
    pub nb_seq: usize,
    pub tables: &'a EntropyCTables,
    pub meta: &'a EntropyMetadata,
    pub flags: EntropyWriteFlags,
}

// Mirrors C `ZSTD_estimateSubBlockSize`.
pub(crate) fn estimate_sub_block_size(input: SubBlockSizeInput<'_>) -> EstimatedBlockSize {
    let SubBlockSizeInput {
        literals,
        of_codes,
        ll_codes,
        ml_codes,
        nb_seq,
        tables,
        meta,
        flags,
    } = input;
    let EntropyWriteFlags {
        write_lit_entropy,
        write_seq_entropy,
    } = flags;
    let est_lit_size =
        estimate_sub_block_size_literal(literals, &tables.huf, &meta.huf, write_lit_entropy);
    let est_block_size = estimate_sub_block_size_sequences(
        of_codes,
        ll_codes,
        ml_codes,
        nb_seq,
        &tables.fse,
        &meta.fse,
        write_seq_entropy,
    );
    EstimatedBlockSize {
        est_lit_size,
        est_block_size: est_block_size + est_lit_size + 3,
    }
}

// Mirrors C `ZSTD_getSequenceLength`: returns the effective (long-length-
// adjusted) literal and match lengths for the sequence at `absolute_pos`.
pub(crate) fn seq_length(
    store: &SeqStore,
    seq: &CompressSeq,
    absolute_pos: usize,
) -> (usize, usize) {
    let mut lit_length = usize::try_from(seq.literals_length).unwrap_or(0);
    let mut match_length = usize::try_from(seq.match_length).unwrap_or(0);
    if store.long_length_pos == absolute_pos {
        if store.long_length_type == LongLengthType::LiteralLength {
            lit_length += 0x10000;
        }
        if store.long_length_type == LongLengthType::MatchLength {
            match_length += 0x10000;
        }
    }
    (lit_length, match_length)
}

// Mirrors C `ZSTD_seqDecompressedSize` (`effective matchLength` + litSize).
pub(crate) fn seq_decompressed_size(
    store: &SeqStore,
    sequences: &[CompressSeq],
    lit_size: usize,
    base: usize,
) -> usize {
    let mut match_length_sum = 0usize;
    for (i, seq) in sequences.iter().enumerate() {
        match_length_sum += seq_length(store, seq, base + i).1;
    }
    match_length_sum + lit_size
}

// Mirrors C `countLiterals`: sums each sequence's effective litLength.
pub(crate) fn count_literals(store: &SeqStore, sequences: &[CompressSeq], base: usize) -> usize {
    sequences
        .iter()
        .enumerate()
        .map(|(i, s)| seq_length(store, s, base + i).0)
        .sum()
}

// Mirrors C `sizeBlockSequences`.
pub(crate) fn size_block_sequences(
    sequences: &[CompressSeq],
    target_budget: usize,
    avg_lit_cost: usize,
    avg_seq_cost: usize,
    first_sub_block: bool,
) -> usize {
    let nb_seqs = sequences.len();
    if nb_seqs == 0 {
        return 0;
    }
    let mut budget = if first_sub_block { 120 * BYTESCALE } else { 0 };
    budget +=
        usize::try_from(sequences[0].literals_length).unwrap_or(0) * avg_lit_cost + avg_seq_cost;
    if budget > target_budget {
        return 1;
    }
    let mut in_size = usize::try_from(sequences[0].literals_length).unwrap_or(0)
        + usize::try_from(sequences[0].match_length).unwrap_or(0);
    let mut n = 1usize;
    for (i, seq) in sequences.iter().enumerate().skip(1) {
        let current_cost =
            usize::try_from(seq.literals_length).unwrap_or(0) * avg_lit_cost + avg_seq_cost;
        budget += current_cost;
        in_size += usize::try_from(seq.literals_length).unwrap_or(0)
            + usize::try_from(seq.match_length).unwrap_or(0);
        if budget > target_budget && budget < in_size * BYTESCALE {
            break;
        }
        n = i + 1;
    }
    n
}
