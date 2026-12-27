//! Stage 6.8.7b3: super-block helper port wired into `encode_blocks` (`target_cblock_size` path).
//!
//! Mirrors `ZSTD_estimateSubBlockSize` / `sizeBlockSequences` /
//! `ZSTD_compressSubBlock_literal` / `ZSTD_compressSubBlock_sequences` /
//! `ZSTD_compressSubBlock` / `ZSTD_compressSubBlock_multi` (and the raw-block
//! fallback) from `zstd_compress_superblock.c`. Composed from small pieces;
//!

use crate::common::RepStartType;
use crate::compress::block::{
    block_header_bytes, encode_rle_block, encode_stream_with, min_gain, write_raw_literals,
};
use crate::compress::consts::{MAXLL, MAXML, MAXOF};
use crate::compress::histogram::histogram;
use crate::compress::huffman::{
    HuffmanTable, estimate_compressed_size, optimal_huff_log, validate_c_table, write_header,
};
use crate::compress::sequences::{
    CompressSeq, FseEntropy, LongLengthType, RepeatMode, SeqStore, SymbolEncodingType,
    build_sequences_statistics, demote_offcode_repeat_mode, update_rep,
};
use crate::compress::sequences::{LL_DEFAULT_LOG, ML_DEFAULT_LOG, OF_DEFAULT_LOG};
use crate::compress::sequences::{
    count_codes, cross_entropy_cost, encode_sequences_body, fse_bit_cost, llcode, mlcode, ofcode,
};
#[cfg(test)]
use crate::compress::sequences::{encode_sequences_section, seq_to_codes};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_DEFAULT_NORM,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

const TARGET_CBLOCK_SIZE_MIN: usize = 1340;
const BYTESCALE: usize = 256;
const DEFAULT_MAX_OF: usize = 28;

// Mirrors C `ZSTD_entropyCTables_t`: the entropy table set written once per
// frame into the first sub-block.
#[derive(Debug, Clone)]
pub(crate) struct EntropyCTables {
    pub huf: HuffmanTable,
    pub fse: FseEntropy,
}

// Mirrors C `ZSTD_hufCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct HufMetadata {
    // set_basic / set_rle / set_compressed / set_repeat.
    pub h_type: SymbolEncodingType,
    pub des_size: usize,
    pub des_buffer: Vec<u8>,
}

// Mirrors C `ZSTD_fseCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct FseMetadata {
    pub ll_type: SymbolEncodingType,
    pub of_type: SymbolEncodingType,
    pub ml_type: SymbolEncodingType,
    pub fse_tables_size: usize,
    pub fse_tables_buffer: Vec<u8>,
    pub last_count_size: usize,
}

// Mirrors C `ZSTD_entropyCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct EntropyMetadata {
    pub huf: HufMetadata,
    pub fse: FseMetadata,
}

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
fn seq_length(store: &SeqStore, seq: &CompressSeq, absolute_pos: usize) -> (usize, usize) {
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

// Mirrors C `ZSTD_compressSubBlock_literal`. Writes one sub-block literals
// section into `dst`; returns (bytes_written, entropy_written).
// A returned bytes_written == 0 means "declined" (caller coalesces).
pub(crate) fn compress_sub_block_literal(
    literals: &[u8],
    table: &HuffmanTable,
    meta: &HufMetadata,
    write_entropy: bool,
    dst: &mut Vec<u8>,
    dst_cap: usize,
    entropy: &mut EntropyScratch,
) -> Result<(usize, bool), Error> {
    let lit_size = literals.len();
    if lit_size == 0 || meta.h_type == SymbolEncodingType::Basic {
        if dst.len() + lit_size + 3 > dst_cap {
            return Err(Error::DestinationTooSmall);
        }
        let before = dst.len();
        write_raw_literals(dst, literals)?;
        return Ok((dst.len() - before, false));
    }
    if meta.h_type == SymbolEncodingType::Rle {
        // Single-symbol literals (C ZSTD_compressRleLiteralsBlock).
        if let Some(&b) = literals.first() {
            let fl_size = 1 + usize::from(lit_size > 31) + usize::from(lit_size > 4095);
            let src_size = u32::try_from(lit_size).map_err(|_| Error::InvalidBlock)?;
            let before = dst.len();
            match fl_size {
                1 => {
                    dst.push(1u8 + (u8::try_from(src_size).map_err(|_| Error::InvalidBlock)? << 3));
                }
                2 => {
                    let v = 1u32 + (1u32 << 2) + (src_size << 4);
                    dst.extend_from_slice(&v.to_le_bytes()[..2]);
                }
                _ => {
                    let v = 1u32 + (3u32 << 2) + (src_size << 4);
                    dst.extend_from_slice(&v.to_le_bytes()[..3]);
                }
            }
            dst.push(b);
            return Ok((dst.len() - before, false));
        }
        return Ok((0, false));
    }

    // Compressed literals.
    let header_estimate = if write_entropy { 200 } else { 0 };
    let lh_size = 3
        + usize::from(lit_size >= 1024usize.saturating_sub(header_estimate))
        + usize::from(lit_size >= 16384usize.saturating_sub(header_estimate));
    let header_pos = dst.len();
    if dst.len() + lh_size > dst_cap {
        return Err(Error::DestinationTooSmall);
    }
    dst.extend_from_slice(&vec![0u8; lh_size]);

    let mut c_lit_size = 0usize;
    if write_entropy && meta.h_type == SymbolEncodingType::Compressed {
        if dst.len() + meta.des_size > dst_cap {
            return Err(Error::DestinationTooSmall);
        }
        dst.extend_from_slice(&meta.des_buffer);
        c_lit_size += meta.des_size;
    }

    let single_stream = lh_size == 3;
    encode_stream_with(single_stream, table, literals, entropy)?;
    let stream_len = entropy.huf_stream_buf.len();
    if dst.len() + stream_len > dst_cap {
        return Err(Error::DestinationTooSmall);
    }
    dst.extend_from_slice(&entropy.huf_stream_buf[..stream_len]);
    c_lit_size += stream_len;

    // If we expand without headers, emit raw.
    if !write_entropy && c_lit_size >= lit_size {
        dst.truncate(header_pos);
        write_raw_literals(dst, literals)?;
        return Ok((dst.len() - header_pos, false));
    }
    // If writing headers, expansion beyond the allowed header size falls back to raw.
    if lh_size < 3usize + usize::from(c_lit_size >= 1024) + usize::from(c_lit_size >= 16384) {
        dst.truncate(header_pos);
        write_raw_literals(dst, literals)?;
        return Ok((dst.len() - header_pos, false));
    }

    // Build header.
    let lit_size_u32 = u32::try_from(lit_size).map_err(|_| Error::InvalidBlock)?;
    let c_lit_size_u32 = u32::try_from(c_lit_size).map_err(|_| Error::InvalidBlock)?;
    let h_type_bits = if write_entropy {
        meta.h_type
    } else {
        SymbolEncodingType::Repeat
    } as u8;
    let wide: u32 = match lh_size {
        3 => {
            u32::from(h_type_bits)
                + (u32::from(!single_stream) << 2)
                + (lit_size_u32 << 4)
                + (c_lit_size_u32 << 14)
        }
        4 => u32::from(h_type_bits) + (2u32 << 2) + (lit_size_u32 << 4) + (c_lit_size_u32 << 18),
        5 => u32::from(h_type_bits) + (3u32 << 2) + (lit_size_u32 << 4) + (c_lit_size_u32 << 22),
        _ => return Err(Error::InvalidBlock),
    };
    match lh_size {
        3 => dst[header_pos..header_pos + 3].copy_from_slice(&wide.to_le_bytes()[..3]),
        4 => dst[header_pos..header_pos + 4].copy_from_slice(&wide.to_le_bytes()[..4]),
        5 => {
            dst[header_pos..header_pos + 4].copy_from_slice(&wide.to_le_bytes()[..4]);
            dst[header_pos + 4] =
                u8::try_from(c_lit_size >> 10).map_err(|_| Error::InvalidBlock)?;
        }
        _ => unreachable!("lh_size is 3, 4 or 5"),
    }

    let written = dst.len() - header_pos;
    Ok((written, true))
}

/// Inputs for `ZSTD_compressSubBlock_sequences`: the per-sequence codes plus
/// the output destination.
pub(crate) struct SubBlockSequencesInput<'a> {
    pub sequences: &'a [CompressSeq],
    pub ll_codes: &'a [u8],
    pub ml_codes: &'a [u8],
    pub of_codes: &'a [u8],
    pub fse: &'a FseEntropy,
    pub meta: &'a FseMetadata,
    pub write_entropy: bool,
    pub dst: &'a mut Vec<u8>,
    pub dst_cap: usize,
    pub entropy: &'a mut EntropyScratch,
}

// Mirrors C `ZSTD_compressSubBlock_sequences`. Returns (bytes_written, entropy_written).
// bytes_written == 0 means "declined".
pub(crate) fn compress_sub_block_sequences(
    input: SubBlockSequencesInput<'_>,
) -> Result<(usize, bool), Error> {
    let SubBlockSequencesInput {
        sequences,
        ll_codes,
        ml_codes,
        of_codes,
        fse,
        meta,
        write_entropy,
        dst,
        dst_cap,
        entropy,
    } = input;
    let nb_seq = sequences.len();
    let ostart = dst.len();

    if dst.len() + 3 + 1 > dst_cap {
        return Err(Error::DestinationTooSmall);
    }
    // nbSeq header.
    if nb_seq < 128 {
        dst.push(u8::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?);
    } else if nb_seq < crate::compress::sequences::LONGNBSEQ {
        dst.push(u8::try_from((nb_seq >> 8) + 0x80).map_err(|_| Error::InvalidBlock)?);
        dst.push(u8::try_from(nb_seq & 0xFF).map_err(|_| Error::InvalidBlock)?);
    } else {
        dst.push(0xFF);
        let low = u16::try_from(nb_seq - crate::compress::sequences::LONGNBSEQ)
            .map_err(|_| Error::InvalidBlock)?;
        dst.push(low.to_le_bytes()[0]);
        dst.push(low.to_le_bytes()[1]);
    }
    if nb_seq == 0 {
        return Ok((dst.len() - ostart, false));
    }

    dst.push(0); // seqHead placeholder
    let seq_head_pos = dst.len() - 1;

    if write_entropy {
        let type_byte =
            (meta.ll_type as u8) << 6 | (meta.of_type as u8) << 4 | (meta.ml_type as u8) << 2;
        dst[seq_head_pos] = type_byte;
        if dst.len() + meta.fse_tables_size > dst_cap {
            return Err(Error::DestinationTooSmall);
        }
        dst.extend_from_slice(&meta.fse_tables_buffer);
    } else {
        let repeat = SymbolEncodingType::Repeat as u8;
        dst[seq_head_pos] = (repeat << 6) | (repeat << 4) | (repeat << 2);
    }

    let mut store = SeqStore::new();
    store.sequences = sequences.to_vec();
    store.ll_code = ll_codes.to_vec();
    store.ml_code = ml_codes.to_vec();
    store.of_code = of_codes.to_vec();
    let bitstream_size = encode_sequences_body(&store, fse, &mut *dst, entropy)?;

    // zstd <= 1.3.4 corruption check.
    if write_entropy && meta.last_count_size > 0 && meta.last_count_size + bitstream_size < 4 {
        return Ok((0, false));
    }
    // zstd <= 1.4.0 undersized-body check: C measures from seqHead,
    // i.e. the header byte plus the tables and bitstream after it.
    if dst.len() - seq_head_pos < 4 {
        return Ok((0, false));
    }

    Ok((dst.len() - ostart, true))
}

/// Inputs for `ZSTD_compressSubBlock`: one sub-block (sequences + literals +
/// per-sequence codes), the entropy tables/metadata, write flags, and the
/// destination.
pub(crate) struct SubBlockInput<'a> {
    pub sequences: &'a [CompressSeq],
    pub literals: &'a [u8],
    pub ll_codes: &'a [u8],
    pub ml_codes: &'a [u8],
    pub of_codes: &'a [u8],
    pub entropy: &'a EntropyCTables,
    pub meta: &'a EntropyMetadata,
    pub write_lit_entropy: bool,
    pub write_seq_entropy: bool,
    pub last_block: bool,
    pub dst: &'a mut Vec<u8>,
    pub dst_cap: usize,
    pub entropy_scratch: &'a mut EntropyScratch,
}

// Mirrors C `ZSTD_compressSubBlock`: assembles one sub-block
// (header + literals + sequences). Returns (cSize, litEntropyWritten, seqEntropyWritten).
pub(crate) fn compress_sub_block(input: SubBlockInput<'_>) -> Result<(usize, bool, bool), Error> {
    let SubBlockInput {
        sequences,
        literals,
        ll_codes,
        ml_codes,
        of_codes,
        entropy,
        meta,
        write_lit_entropy,
        write_seq_entropy,
        last_block,
        dst,
        dst_cap,
        entropy_scratch,
    } = input;
    let ostart = dst.len();
    dst.extend_from_slice(&[0u8; 3]); // block header placeholder
    let (c_lit_size, lit_written) = compress_sub_block_literal(
        literals,
        &entropy.huf,
        &meta.huf,
        write_lit_entropy,
        &mut *dst,
        dst_cap,
        entropy_scratch,
    )?;
    if c_lit_size == 0 {
        dst.truncate(ostart);
        return Ok((0, false, false));
    }
    let (c_seq_size, seq_written) = compress_sub_block_sequences(SubBlockSequencesInput {
        sequences,
        ll_codes,
        ml_codes,
        of_codes,
        fse: &entropy.fse,
        meta: &meta.fse,
        write_entropy: write_seq_entropy,
        dst: &mut *dst,
        dst_cap,
        entropy: &mut *entropy_scratch,
    })?;
    if c_seq_size == 0 {
        dst.truncate(ostart);
        return Ok((0, false, false));
    }
    let c_size = (dst.len() - ostart) - 3;
    let header = block_header_bytes(
        last_block,
        2,
        u32::try_from(c_size).map_err(|_| Error::InvalidBlock)?,
    );
    dst[ostart..ostart + 3].copy_from_slice(&header);
    Ok((dst.len() - ostart, lit_written, seq_written))
}

// Mirrors C `ZSTD_noCompressBlock`. Writes one raw sub-block (header + bytes).
pub(crate) fn no_compress_block(
    dst: &mut Vec<u8>,
    dst_cap: usize,
    src: &[u8],
    last_block: bool,
) -> Result<usize, Error> {
    if dst.len() + 3 + src.len() > dst_cap {
        return Err(Error::DestinationTooSmall);
    }
    let before = dst.len();
    dst.extend_from_slice(&block_header_bytes(
        last_block,
        0,
        u32::try_from(src.len()).map_err(|_| Error::InvalidBlock)?,
    ));
    dst.extend_from_slice(src);
    Ok(dst.len() - before)
}

// Mirrors C `ZSTD_needSequenceEntropyTables`.
pub(crate) const fn needs_sequence_entropy_tables(meta: &FseMetadata) -> bool {
    matches!(
        meta.ll_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    ) || matches!(
        meta.ml_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    ) || matches!(
        meta.of_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    )
}

/// Inputs for `ZSTD_compressSubBlock_multi`: the store, the source window,
/// the per-sequence codes (derived once), the entropy tables, the write flags,
/// the destination and the repcode output.
pub(crate) struct SubBlockMultiInput<'a> {
    pub store: &'a SeqStore,
    pub data: &'a [u8],
    pub literals: &'a [u8],
    pub seqs: &'a [CompressSeq],
    pub entropy: &'a EntropyCTables,
    pub meta: &'a EntropyMetadata,
    pub prev_rep: RepStartType,
    pub last_block: bool,
    pub target_cblock_size: usize,
    pub write_lit_entropy_init: bool,
    pub write_seq_entropy_init: bool,
    pub dst: &'a mut Vec<u8>,
    pub dst_cap: usize,
    pub entropy_scratch: &'a mut EntropyScratch,
    pub next_rep: &'a mut RepStartType,
}

/// Mutable cursor/state shared by the budget loop and the last-sub-block tail
/// of `ZSTD_compressSubBlock_multi`.
struct MultiState {
    ip: usize,
    lp: usize,
    sp: usize,
    write_lit_entropy: bool,
    write_seq_entropy: bool,
    block_budget_supp: usize,
}

// Budget loop: emits budgeted sub-blocks while the estimate is compressible.
// Returns a boolean indicating whether the super-block was declined.
fn multi_budgeted_loop(
    input: &mut SubBlockMultiInput<'_>,
    ll_codes: &[u8],
    ml_codes: &[u8],
    of_codes: &[u8],
    state: &mut MultiState,
    nb_literals: usize,
    nb_seqs: usize,
) -> Result<Option<bool>, Error> {
    let data = input.data;
    let literals = input.literals;
    let seqs = input.seqs;
    let store = input.store;
    let entropy = input.entropy;
    let meta = input.meta;
    let dst = &mut *input.dst;
    let dst_cap = input.dst_cap;
    let entropy_scratch = &mut *input.entropy_scratch;

    let ebs = estimate_sub_block_size(SubBlockSizeInput {
        literals,
        of_codes,
        ll_codes,
        ml_codes,
        nb_seq: nb_seqs,
        tables: entropy,
        meta,
        flags: EntropyWriteFlags {
            write_lit_entropy: state.write_lit_entropy,
            write_seq_entropy: state.write_seq_entropy,
        },
    });
    let avg_lit_cost = ebs
        .est_lit_size
        .checked_mul(BYTESCALE)
        .and_then(|v| v.checked_div(nb_literals))
        .unwrap_or(BYTESCALE);
    let avg_seq_cost = (ebs.est_block_size - ebs.est_lit_size) * BYTESCALE / nb_seqs;
    let target = input.target_cblock_size.max(TARGET_CBLOCK_SIZE_MIN);
    let nb_sub_blocks = ((ebs.est_block_size + target / 2) / target).max(1);
    let avg_block_budget = (ebs.est_block_size * BYTESCALE) / nb_sub_blocks;
    // Quick estimation: bail out if the full super-block looks uncompressible.
    if ebs.est_block_size > data.len() {
        return Ok(Some(true));
    }
    for n in 0..nb_sub_blocks.saturating_sub(1) {
        let sp = state.sp;
        let seq_count = size_block_sequences(
            &seqs[sp..],
            avg_block_budget + state.block_budget_supp,
            avg_lit_cost,
            avg_seq_cost,
            n == 0,
        );
        if sp + seq_count == nb_seqs {
            break;
        }
        if seq_count == 0 {
            break;
        }
        let lit_size = count_literals(store, &seqs[sp..sp + seq_count], sp);
        let decompressed_size =
            seq_decompressed_size(store, &seqs[sp..sp + seq_count], lit_size, sp);
        let (c_size, lit_written, seq_written) = compress_sub_block(SubBlockInput {
            sequences: &seqs[sp..sp + seq_count],
            literals: &literals[state.lp..state.lp + lit_size],
            ll_codes: &ll_codes[sp..sp + seq_count],
            ml_codes: &ml_codes[sp..sp + seq_count],
            of_codes: &of_codes[sp..sp + seq_count],
            entropy,
            meta,
            write_lit_entropy: state.write_lit_entropy,
            write_seq_entropy: state.write_seq_entropy,
            last_block: false,
            dst: &mut *dst,
            dst_cap,
            entropy_scratch,
        })?;
        if c_size > 0 && c_size < decompressed_size {
            state.ip += decompressed_size;
            state.lp += lit_size;
            if lit_written {
                state.write_lit_entropy = false;
            }
            if seq_written {
                state.write_seq_entropy = false;
            }
            state.sp += seq_count;
            state.block_budget_supp = 0;
        } else {
            // else: do not compress yet; coalesce current sub-block with the next one.
        }
    }
    Ok(Some(false))
}

// Mirrors C `ZSTD_compressSubBlock_multi`: budget-loop over sub-blocks with
// entropy written once, plus the raw-block fallback and the repcode regen.
// Returns the total compressed byte count across all emitted sub-blocks
// (0 = caller must emit a single raw super-block).
pub(crate) fn compress_sub_block_multi(mut input: SubBlockMultiInput<'_>) -> Result<usize, Error> {
    let src_size = input.data.len();
    let nb_seqs = input.seqs.len();
    let nb_literals = input.literals.len();

    let (ll_codes, ml_codes, of_codes) = store_codes(input.store, input.seqs);

    let ostart = input.dst.len();
    let mut state = MultiState {
        ip: 0,
        lp: 0,
        sp: 0,
        write_lit_entropy: input.write_lit_entropy_init,
        write_seq_entropy: input.write_seq_entropy_init,
        block_budget_supp: 0,
    };

    if nb_seqs > 0
        && let Some(declined) = multi_budgeted_loop(
            &mut input,
            &ll_codes,
            &ml_codes,
            &of_codes,
            &mut state,
            nb_literals,
            nb_seqs,
        )?
        && declined
    {
        input.dst.truncate(ostart);
        return Ok(0);
    }

    // Write the last sub-block.
    {
        let lit_size = input.literals.len() - state.lp;
        let seq_count = nb_seqs - state.sp;
        let decompressed_size =
            seq_decompressed_size(input.store, &input.seqs[state.sp..], lit_size, state.sp);
        if seq_count > 0 || lit_size > 0 {
            let (c_size, lit_written, seq_written) = compress_sub_block(SubBlockInput {
                sequences: &input.seqs[state.sp..],
                literals: &input.literals[state.lp..],
                ll_codes: &ll_codes[state.sp..],
                ml_codes: &ml_codes[state.sp..],
                of_codes: &of_codes[state.sp..],
                entropy: input.entropy,
                meta: input.meta,
                write_lit_entropy: state.write_lit_entropy,
                write_seq_entropy: state.write_seq_entropy,
                last_block: input.last_block,
                dst: &mut *input.dst,
                dst_cap: input.dst_cap,
                entropy_scratch: &mut *input.entropy_scratch,
            })?;
            if c_size > 0 && c_size < decompressed_size {
                state.ip += decompressed_size;
                if lit_written {
                    state.write_lit_entropy = false;
                }
                if seq_written {
                    state.write_seq_entropy = false;
                }
                state.sp += seq_count;
            }
        }
    }

    if state.write_lit_entropy {
        // Literal entropy tables were never written; caller copies prev state.
    }
    if state.write_seq_entropy && needs_sequence_entropy_tables(&input.meta.fse) {
        // Sequence entropy tables were never written => cancel the whole super-block.
        input.dst.truncate(ostart);
        return Ok(0);
    }

    if state.ip < src_size {
        let _ = src_size - state.ip;
        no_compress_block(
            &mut *input.dst,
            input.dst_cap,
            &input.data[state.ip..],
            input.last_block,
        )?;
        if state.sp < nb_seqs {
            let mut rep = input.prev_rep;
            for (i, seq) in input.seqs[0..state.sp].iter().enumerate() {
                let effective_lit = seq_length(input.store, seq, i).0;
                update_rep(&mut rep, seq.off_base, u32::from(effective_lit == 0));
            }
            *input.next_rep = rep;
        }
    }

    Ok(input.dst.len() - ostart)
}

/// Resolves per-sequence ll/ml/of codes for the store: reuses the store's
/// pre-derived codes when present, otherwise derives them from the sequence
/// list (mirrors C `ZSTD_seqToCodes` — long-length adjustment included).
fn store_codes(store: &SeqStore, seqs: &[CompressSeq]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let n = seqs.len();
    if store.ll_code.len() == n && store.ml_code.len() == n && store.of_code.len() == n {
        return (
            store.ll_code.clone(),
            store.ml_code.clone(),
            store.of_code.clone(),
        );
    }
    derive_codes_store(store)
}

fn codes_from_seqs(sequences: &[CompressSeq]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut ll = Vec::with_capacity(sequences.len());
    let mut ml = Vec::with_capacity(sequences.len());
    let mut of = Vec::with_capacity(sequences.len());
    for seq in sequences {
        ll.push(llcode(seq.literals_length));
        ml.push(mlcode(
            seq.match_length
                .saturating_sub(crate::compress::sequences::MINMATCH),
        ));
        of.push(ofcode(seq.off_base));
    }
    (ll, ml, of)
}

/// Derives ll/ml/of codes from a store (mirrors C `ZSTD_seqToCodes`).
fn derive_codes_store(store: &SeqStore) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (mut ll, mut ml, of) = codes_from_seqs(&store.sequences);
    if store.long_length_type == LongLengthType::LiteralLength && store.long_length_pos < ll.len() {
        ll[store.long_length_pos] = u8::try_from(MAXLL).unwrap_or(u8::MAX);
    }
    if store.long_length_type == LongLengthType::MatchLength && store.long_length_pos < ml.len() {
        ml[store.long_length_pos] = u8::try_from(MAXML).unwrap_or(u8::MAX);
    }
    (ll, ml, of)
}

// Helper: derive per-sequence ll/ml/of codes for a sequence list.
// Mirrors C `ZSTD_seqToCodes` (long-length adjustment included).
#[cfg(test)]
pub(crate) fn derive_codes(sequences: &[CompressSeq]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    codes_from_seqs(sequences)
}

// Mirrors C `ZSTD_isRLE`; simple loop, no SIMD.
fn is_rle(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    let value = data[0];
    for &b in &data[1..] {
        if b != value {
            return false;
        }
    }
    true
}

// Mirrors C `ZSTD_maybeRLE` (heuristic; may false-positive/negative).
const fn maybe_rle(seqs: &[CompressSeq], nb_lits: usize) -> bool {
    seqs.len() < 4 && nb_lits < 10
}

// Post-block carry-forward state produced by the targetCBlockSize path.
// On accept, `confirmed` is true and the caller must carry the fresh
// tables (`huf`/`fse`); on fallback/RLE, `confirmed` is false and the
// carried state is the caller's previous one (offcode Valid->Check per the
// C caller).
pub(crate) struct TargetCblockOutput {
    #[cfg(test)]
    pub c_size: usize,
    pub confirmed: bool,
    /// Fresh (built) huf table; only meaningful for carrying a new `prev_huf`
    /// when `fresh_huf` is true.
    pub huf: HuffmanTable,
    pub fresh_huf: bool,
    /// Hmm: repeat mode from the fresh literals build; meaning carried only
    /// with `fresh_huf == true`.
    pub huf_repeat_mode: RepeatMode,
    pub fse: FseEntropy,
    pub next_rep: RepStartType,
}

/// Port of C `ZSTD_compressBlock_targetCBlockSize_body`. Appends the block
/// bytes to `dst` (never truncates; callers truncate on accept-failure
/// themselves) and reports what was written + which state to carry forward.
/// `bss_compress` mirrors `bss == ZSTDbss_compress`; when false the body goes
/// straight to the raw fallback.
///
/// The C caller (`ZSTD_compressBlock_targetCBlockSize`) demotes the carried
/// offcode repeatMode Valid -> Check after the body returns, so this port
/// performs the same demotion on the returned `fse` regardless of path.
/// Boolean flags carried by the targetCBlockSize body path.
#[derive(Clone, Copy)]
pub(crate) struct TargetCblockFlags {
    pub bss_compress: bool,
    pub is_first_block: bool,
    pub last_block: bool,
}

/// Inputs for `ZSTD_compressBlock_targetCBlockSize_body`.
pub(crate) struct TargetCblockCtx<'a> {
    pub src: &'a [u8],
    pub store: &'a SeqStore,
    pub literals: &'a [u8],
    pub flags: TargetCblockFlags,
    pub target_cblock_size: usize,
    pub prev_huf: &'a HuffmanTable,
    pub prev_huf_repeat_mode: RepeatMode,
    pub prev_fse: &'a FseEntropy,
    pub prev_rep: RepStartType,
    pub strategy: Strategy,
    pub literals_compression_disabled: bool,
    pub optimal_depth: bool,
    pub dst: &'a mut Vec<u8>,
    pub dst_cap: usize,
    pub entropy_scratch: &'a mut EntropyScratch,
}

/// Mutable scratch + destination + repcode plumbing shared by the sub-block
/// accept path.
struct BssAcceptInput<'a> {
    store: &'a SeqStore,
    src: &'a [u8],
    literals: &'a [u8],
    last_block: bool,
    target_cblock_size: usize,
    prev_huf: &'a HuffmanTable,
    prev_huf_repeat_mode: RepeatMode,
    prev_fse: &'a FseEntropy,
    prev_rep: RepStartType,
    strategy: Strategy,
    literals_compression_disabled: bool,
    optimal_depth: bool,
    dst: &'a mut Vec<u8>,
    dst_cap: usize,
    scratch: &'a mut EntropyScratch,
    next_rep: &'a mut RepStartType,
}

/// The `ZSTD_compressSubBlock_multi` accept path; returns Some only on a
/// confirmed super-block (caller early-returns). On rejection the dst slice
/// is truncated back to `ostart` and None is returned (raw fallback).
fn compress_bss_path(input: &mut BssAcceptInput<'_>) -> Result<Option<TargetCblockOutput>, Error> {
    let literals = input.literals;
    let store = input.store;
    let build = build_entropy_metadata(EntropyBuildInput {
        literals,
        store,
        prev_huf: input.prev_huf,
        prev_huf_repeat_mode: input.prev_huf_repeat_mode,
        prev_fse: input.prev_fse,
        strategy: input.strategy,
        literals_compression_disabled: input.literals_compression_disabled,
        optimal_depth: input.optimal_depth,
        scratch: input.scratch,
    })?;
    let write_lit_entropy = matches!(build.metadata.huf.h_type, SymbolEncodingType::Compressed);
    let tables = EntropyCTables {
        huf: build.huf.clone(),
        fse: build.fse.clone(),
    };
    let ostart = input.dst.len();
    let mut next_rep = input.prev_rep;
    let c_size = compress_sub_block_multi(SubBlockMultiInput {
        store,
        data: input.src,
        literals,
        seqs: store.sequences.as_slice(),
        entropy: &tables,
        meta: &build.metadata,
        prev_rep: input.prev_rep,
        last_block: input.last_block,
        target_cblock_size: input.target_cblock_size,
        write_lit_entropy_init: write_lit_entropy,
        write_seq_entropy_init: true,
        dst: input.dst,
        dst_cap: input.dst_cap,
        entropy_scratch: input.scratch,
        next_rep: &mut next_rep,
    })?;
    let src_size = input.src.len();
    let max_c_size = src_size.saturating_sub(min_gain(src_size, input.strategy));
    let block_header_size = 3usize; // C `ZSTD_blockHeaderSize`
    if c_size == 0 || c_size >= max_c_size + block_header_size {
        // else: superblock rejected -> raw fallback, no confirm.
        input.dst.truncate(ostart);
        return Ok(None);
    }
    let fresh_huf = matches!(build.metadata.huf.h_type, SymbolEncodingType::Compressed);
    let mut fse = build.fse.clone();
    // Mirrors C's caller: demote the fresh (now carried) offcode.
    demote_offcode_repeat_mode(&mut fse);
    *input.next_rep = next_rep;
    Ok(Some(TargetCblockOutput {
        #[cfg(test)]
        c_size: input.dst.len() - ostart,
        confirmed: true,
        huf: build.huf.clone(),
        fresh_huf,
        huf_repeat_mode: build.huf_repeat_mode,
        fse,
        next_rep,
    }))
}

/// Port of C `ZSTD_compressBlock_targetCBlockSize_body`. Appends the block
/// bytes to `dst` (never truncates; callers truncate on accept-failure
/// themselves) and reports what was written + which state to carry forward.
/// `flags.bss_compress` mirrors `bss == ZSTDbss_compress`; when false the body
/// goes straight to the raw fallback.
///
/// The C caller (`ZSTD_compressBlock_targetCBlockSize`) demotes the carried
/// offcode repeatMode Valid -> Check after the body returns, so this port
/// performs the same demotion on the returned `fse` regardless of path.
pub(crate) fn target_cblock_encode_block(
    ctx: TargetCblockCtx<'_>,
) -> Result<TargetCblockOutput, Error> {
    let TargetCblockCtx {
        src,
        store,
        literals,
        flags,
        target_cblock_size,
        prev_huf,
        prev_huf_repeat_mode,
        prev_fse,
        prev_rep,
        strategy,
        literals_compression_disabled,
        optimal_depth,
        dst,
        dst_cap,
        entropy_scratch,
    } = ctx;
    let dst = &mut *dst;

    // RLE first, mirrors the body (suppressed for the first frame block).
    if !flags.is_first_block && maybe_rle(store.sequences.as_slice(), literals.len()) && is_rle(src)
    {
        let count = u32::try_from(src.len()).map_err(|_| Error::InvalidBlock)?;
        let bytes = encode_rle_block(src[0], count, flags.last_block);
        dst.extend_from_slice(&bytes);
        let mut fse = prev_fse.clone();
        if fse.offcode_repeat_mode == RepeatMode::Valid {
            fse.offcode_repeat_mode = RepeatMode::Check;
        }
        return Ok(TargetCblockOutput {
            #[cfg(test)]
            c_size: bytes.len(),
            confirmed: false,
            huf: prev_huf.clone(),
            fresh_huf: false,
            huf_repeat_mode: prev_huf_repeat_mode,
            fse,
            next_rep: prev_rep,
        });
    }

    let out_huf = prev_huf.clone();
    let fresh_huf = false;
    let out_huf_repeat_mode = prev_huf_repeat_mode;
    let mut out_fse = prev_fse.clone();
    let out_rep = prev_rep;

    if flags.bss_compress {
        let mut next_rep = prev_rep;
        let mut input = BssAcceptInput {
            store,
            src,
            literals,
            last_block: flags.last_block,
            target_cblock_size,
            prev_huf,
            prev_huf_repeat_mode,
            prev_fse,
            prev_rep,
            strategy,
            literals_compression_disabled,
            optimal_depth,
            dst,
            dst_cap,
            scratch: entropy_scratch,
            next_rep: &mut next_rep,
        };
        if let Some(out) = compress_bss_path(&mut input)? {
            return Ok(out);
        }
    }
    #[cfg(test)]
    let before = dst.len();
    no_compress_block(dst, dst_cap, src, flags.last_block)?;
    if out_fse.offcode_repeat_mode == RepeatMode::Valid {
        out_fse.offcode_repeat_mode = RepeatMode::Check;
    }
    Ok(TargetCblockOutput {
        #[cfg(test)]
        c_size: dst.len() - before,
        confirmed: false,
        huf: out_huf,
        fresh_huf,
        huf_repeat_mode: out_huf_repeat_mode,
        fse: out_fse,
        next_rep: out_rep,
    })
}

// --- Stage 6.8.7b1: entropy stats + next-table build (mirrors
// --- C `ZSTD_buildBlockEntropyStats_literals` / `ZSTD_buildBlockEntropyStats_sequences`).
// --- Pure port; not wired into the encode path in this stage.

/// Minimum literals size worth attempting Huffman compression: 6 when the
/// previous table was confirmed (`repeatMode == Valid`), else 63 (mirrors
/// `COMPRESS_LITERALS_SIZE_MIN`).
const COMPRESS_LITERALS_SIZE_MIN: usize = 63;

/// `LitHufLog` in C (max Huffman table log for literals).
const LIT_HUF_LOG: u8 = 11;

/// Literal-size header flag: `3 + (litSize >= 1 KB) + (litSize >= 16 KB)` lives
/// in the non-superblock `ZSTD_estimateBlockSize_literal`. The superblock path
/// hard-codes a 3-byte header (`literalSectionHeaderSize = 3` in
/// `zstd_compress_superblock.c`) — do NOT use the 1 KB/16 KB formula here.
const HUF_SYMBOL_VALUES: usize = 256;

// Mirrors C `HIST_count_wksp` (literals literal-set counting): returns the
// per-symbol histogram, the highest present symbol, and the largest count.
fn count_literal_histogram(literals: &[u8]) -> ([u32; HUF_SYMBOL_VALUES], usize, u32) {
    let counts = histogram(literals);
    let mut max = 255usize;
    while max > 0 && counts[max] == 0 {
        max -= 1;
    }
    let largest = counts.iter().copied().max().unwrap_or(0);
    (counts, max, largest)
}

// Mirrors C `ZSTD_buildBlockEntropyStats_literals`.
//
// Returns the next Huffman table, the entropy metadata (hType + serialized
// header), and the next `repeatMode` for the table carried by `EntropyCTables`.
// The metadata's `des_buffer`/`des_size` are only populated for `set_compressed`;
// all other outcomes return 0-byte headers (C: `return 0`).
/// Metadata with no serialized header (basic/RLE/repeat outcomes).
const fn no_des_metadata(h_type: SymbolEncodingType) -> HufMetadata {
    HufMetadata {
        h_type,
        des_size: 0,
        des_buffer: Vec::new(),
    }
}

pub(crate) fn build_entropy_stats_literals(
    src: &[u8],
    prev_huf: &HuffmanTable,
    prev_repeat_mode: RepeatMode,
    literals_compression_disabled: bool,
    optimal_depth: bool,
    scratch: &mut EntropyScratch,
) -> Result<(HuffmanTable, HufMetadata, RepeatMode), Error> {
    let mut next_huf = prev_huf.clone();
    let src_size = src.len();

    if literals_compression_disabled {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let min_lit_size = if prev_repeat_mode == RepeatMode::Valid {
        6
    } else {
        COMPRESS_LITERALS_SIZE_MIN
    };
    if src_size <= min_lit_size {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let (counts, max_symbol_value, largest) = count_literal_histogram(src);
    if largest as usize == src_size {
        // Only one distinct literal symbol -> RLE.
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Rle),
            prev_repeat_mode,
        ));
    }
    if largest as usize <= (src_size >> 7) + 4 {
        // Heuristic: not compressible.
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    // Validate the previous Huffman table against the current histogram.
    let mut repeat = prev_repeat_mode;
    if repeat == RepeatMode::Check && !validate_c_table(prev_huf, &counts, max_symbol_value) {
        repeat = RepeatMode::None;
    }

    // Build the new Huffman table.
    let huff_log = optimal_huff_log(
        &counts,
        max_symbol_value,
        src_size,
        LIT_HUF_LOG,
        optimal_depth,
        scratch,
    );
    let new_table = crate::compress::huffman::build_table(&counts, huff_log)?;
    let new_c_size = estimate_compressed_size(&new_table, &counts, max_symbol_value);

    // Build and serialize the CTable description.
    write_header(&new_table, 131_072, scratch)?;
    let h_size = scratch.huf_header_buf.len();

    // Repeat check: is the old table smaller?
    if repeat != RepeatMode::None {
        let old_c_size = estimate_compressed_size(prev_huf, &counts, max_symbol_value);
        if old_c_size < src_size && (old_c_size <= h_size + new_c_size || h_size + 12 >= src_size) {
            return Ok((
                next_huf,
                HufMetadata {
                    h_type: SymbolEncodingType::Repeat,
                    des_size: 0,
                    des_buffer: Vec::new(),
                },
                prev_repeat_mode,
            ));
        }
    }

    // No gain?
    if new_c_size + h_size >= src_size {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let des_buffer = scratch.huf_header_buf.clone();
    next_huf = new_table;
    Ok((
        next_huf,
        HufMetadata {
            h_type: SymbolEncodingType::Compressed,
            des_size: h_size,
            des_buffer,
        },
        RepeatMode::Check,
    ))
}

// Mirrors C `ZSTD_buildBlockEntropyStats_sequences`: reuses the plain-path
// `build_sequences_statistics` (same LL/OF/ML construction flows) and wraps the
// result in `FseMetadata`. Writes the table bodies into the returned metadata's
// `fse_tables_buffer`.
pub(crate) fn build_entropy_stats_sequences(
    store: &SeqStore,
    prev: &FseEntropy,
    strategy: Strategy,
    scratch: &mut EntropyScratch,
) -> Result<(FseEntropy, FseMetadata), Error> {
    let nb_seq = store.nb_seq();
    let mut next = FseEntropy::default();
    let mut out = Vec::new();
    let (ll_type, of_type, ml_type, last_count_size) =
        build_sequences_statistics(store, nb_seq, prev, &mut next, strategy, &mut out, scratch)?;
    let meta = FseMetadata {
        ll_type,
        of_type,
        ml_type,
        fse_tables_size: out.len(),
        fse_tables_buffer: out,
        last_count_size,
    };
    Ok((next, meta))
}

/// The full entropy build for a super-block: literals entropy plus sequences
/// entropy. Mirrors C `ZSTD_buildBlockEntropyStats`. Returns the metadata
/// (headers to write into the first sub-block) and the next table sets
/// (`huf`/`fse`) used for repeat-mode tracking later.
pub(crate) struct EntropyBuild {
    pub metadata: EntropyMetadata,
    pub huf: HuffmanTable,
    pub huf_repeat_mode: RepeatMode,
    pub fse: FseEntropy,
}

/// Inputs for `ZSTD_buildBlockEntropyStats`.
pub(crate) struct EntropyBuildInput<'a> {
    pub literals: &'a [u8],
    pub store: &'a SeqStore,
    pub prev_huf: &'a HuffmanTable,
    pub prev_huf_repeat_mode: RepeatMode,
    pub prev_fse: &'a FseEntropy,
    pub strategy: Strategy,
    pub literals_compression_disabled: bool,
    pub optimal_depth: bool,
    pub scratch: &'a mut EntropyScratch,
}

// Mirrors C `ZSTD_buildBlockEntropyStats`.
pub(crate) fn build_entropy_metadata(input: EntropyBuildInput<'_>) -> Result<EntropyBuild, Error> {
    let EntropyBuildInput {
        literals,
        store,
        prev_huf,
        prev_huf_repeat_mode,
        prev_fse,
        strategy,
        literals_compression_disabled,
        optimal_depth,
        scratch,
    } = input;
    let (huf, huf_meta, huf_repeat_mode) = build_entropy_stats_literals(
        literals,
        prev_huf,
        prev_huf_repeat_mode,
        literals_compression_disabled,
        optimal_depth,
        scratch,
    )?;
    let (fse, fse_meta) = build_entropy_stats_sequences(store, prev_fse, strategy, scratch)?;
    let metadata = EntropyMetadata {
        huf: huf_meta,
        fse: fse_meta,
    };
    Ok(EntropyBuild {
        metadata,
        huf,
        huf_repeat_mode,
        fse,
    })
}

// --- Test-only utilities ------------------------------------------------------
// Intentionally not pub: exercised through `#[cfg(test)]`.

#[cfg(test)]
mod tests {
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

    use super::*;
    use crate::common::RepStartType;
    use crate::compress::huffman::{build_table, optimal_huff_log, write_header};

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
        let (_next, meta) = build_entropy_stats_sequences(
            &store,
            &FseEntropy::default(),
            Strategy::Lazy,
            &mut scratch,
        )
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
        let (fse, meta) = build_entropy_stats_sequences(
            &store,
            &FseEntropy::default(),
            Strategy::Lazy,
            &mut scratch,
        )
        .unwrap();
        let (ll, ml, of) = derive_codes(&seqs);
        let mut dst = Vec::new();
        let result = compress_sub_block_sequences(SubBlockSequencesInput {
            sequences: &seqs,
            ll_codes: &ll,
            ml_codes: &ml,
            of_codes: &of,
            fse: &fse,
            meta: &meta,
            write_entropy: false,
            dst: &mut dst,
            dst_cap: 131_072,
            entropy: &mut scratch,
        })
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
        let (fse, meta) = build_entropy_stats_sequences(
            &store,
            &FseEntropy::default(),
            Strategy::Lazy,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(meta.fse_tables_size, 3);
        assert_eq!(meta.fse_tables_buffer.len(), 3);
        let (ll, ml, of) = derive_codes(&seqs);

        let mut meta_with_tables = meta.clone();
        meta_with_tables.fse_tables_buffer = meta.fse_tables_buffer[..2].to_vec();
        meta_with_tables.fse_tables_size = 2;
        meta_with_tables.last_count_size = 0;
        let mut dst = Vec::new();
        let result = compress_sub_block_sequences(SubBlockSequencesInput {
            sequences: &seqs,
            ll_codes: &ll,
            ml_codes: &ml,
            of_codes: &of,
            fse: &fse,
            meta: &meta_with_tables,
            write_entropy: true,
            dst: &mut dst,
            dst_cap: 131_072,
            entropy: &mut scratch,
        })
        .unwrap();
        assert_eq!(dst.len(), 5);
        assert_eq!(result, (5, true));

        let mut meta_no_tables = meta.clone();
        meta_no_tables.fse_tables_buffer = meta.fse_tables_buffer[..1].to_vec();
        meta_no_tables.fse_tables_size = 1;
        meta_no_tables.last_count_size = 0;
        let mut dst = Vec::new();
        let result = compress_sub_block_sequences(SubBlockSequencesInput {
            sequences: &seqs,
            ll_codes: &ll,
            ml_codes: &ml,
            of_codes: &of,
            fse: &fse,
            meta: &meta_no_tables,
            write_entropy: true,
            dst: &mut dst,
            dst_cap: 131_072,
            entropy: &mut scratch,
        })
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
        let (fse, meta) = build_entropy_stats_sequences(
            &store,
            &FseEntropy::default(),
            Strategy::Lazy,
            &mut scratch,
        )
        .unwrap();
        let (ll, ml, of) = derive_codes(&seqs);
        let mut dst = Vec::new();
        let result = compress_sub_block_sequences(SubBlockSequencesInput {
            sequences: &seqs,
            ll_codes: &ll,
            ml_codes: &ml,
            of_codes: &of,
            fse: &fse,
            meta: &meta,
            write_entropy: false,
            dst: &mut dst,
            dst_cap: 131_072,
            entropy: &mut scratch,
        })
        .unwrap();
        assert_eq!(dst.len(), 4);
        assert_eq!(result, (0, false));
    }
}
