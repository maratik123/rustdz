use super::super::block::PrevHufTable;
use super::super::fse::CTable;
use super::super::histogram::histogram;
use super::super::huffman::{
    build_table as build_huf_table, estimate_compressed_size, optimal_huff_log, validate_c_table,
    write_header,
};
use super::super::params::CParams;
use super::super::sequences::{
    CompressSeq, DEFAULTMAXOF, EntropyContext, FseEntropy, LL_DEFAULT_LOG, LONGNBSEQ,
    ML_DEFAULT_LOG, OF_DEFAULT_LOG, RepeatMode, SymbolEncodingType, build_table as build_fse_table,
    count_codes, cross_entropy_cost, fse_bit_cost, llcode, mlcode, ofcode, select_encoding_type,
};
use crate::compress::consts::{
    BLOCKSIZE_MAX, LL_FSE_LOG, MAX_NB_BLOCK_SPLITS, MAXLL, MAXML, MIN_SEQUENCES_BLOCK_SPLITTING,
    ML_FSE_LOG, OF_FSE_LOG,
};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_BITS, OF_DEFAULT_NORM,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

pub(crate) fn splitter_enabled(params: &CParams) -> bool {
    params.strategy >= Strategy::BtOpt && params.window_log.get() >= 17
}

pub(crate) fn count_seq_store_literals_bytes(seqs: &[CompressSeq]) -> usize {
    seqs.iter().map(|s| s.literals_length as usize).sum()
}

pub(crate) fn count_seq_store_match_bytes(seqs: &[CompressSeq]) -> usize {
    seqs.iter().map(|s| s.match_length as usize).sum()
}

pub(crate) fn nb_seq_header_bytes(nb_seq: usize) -> usize {
    // C: 1 /* seqHead */ + 1 /* min seqSize size */ + (nbSeq >= 128) + (nbSeq >= LONGNBSEQ).
    2usize + usize::from(nb_seq >= 128) + usize::from(nb_seq >= LONGNBSEQ)
}

/// Port of C `ZSTD_buildBlockEntropyStats_literals` +
/// `ZSTD_estimateBlockSize_literal`. Returns the estimate of the literals
/// section (header + content, including `hufDesSize` when a fresh table is
/// emitted and multi-stream 6-byte jump table when needed), mirroring C.
pub(crate) fn estimate_literals_section(
    literals: &[u8],
    prev_huf: Option<&PrevHufTable>,
    strategy: Strategy,
    entropy: &mut EntropyScratch,
) -> usize {
    let lit_size = literals.len();
    let header = 3usize + usize::from(lit_size >= 1024) + usize::from(lit_size >= 16384);
    let single_stream = lit_size < 256;

    // small ? don't even attempt compression (speed opt)
    let repeat = prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let min_lit_size = if repeat == RepeatMode::Valid { 6 } else { 63 };
    if lit_size <= min_lit_size {
        return lit_size; // set_basic
    }

    // histogram
    let counts = histogram(literals);
    let mut max_symbol_value = 255usize;
    while max_symbol_value > 0 && counts[max_symbol_value] == 0 {
        max_symbol_value -= 1;
    }
    let largest = counts.iter().copied().max().unwrap_or(0);
    if largest as usize == lit_size {
        return 1; // set_rle
    }
    if largest <= u32::try_from((lit_size >> 7) + 4).unwrap_or(u32::MAX) {
        return lit_size; // set_basic
    }

    // validate the previous Huffman table
    let mut repeat = repeat;
    if repeat == RepeatMode::Check {
        let valid = prev_huf.is_some_and(|p| validate_c_table(&p.table, &counts, max_symbol_value));
        if !valid {
            repeat = RepeatMode::None;
        }
    }

    // Build Huffman Tree
    let optimal_depth = strategy >= Strategy::BtUltra;
    let huff_log = optimal_huff_log(
        &counts,
        max_symbol_value,
        lit_size,
        11,
        optimal_depth,
        entropy,
    );
    let Ok(table) = build_huf_table(&counts, huff_log) else {
        return lit_size; // C: return litSize on error
    };
    let Ok(()) = write_header(&table, BLOCKSIZE_MAX as usize, entropy) else {
        return lit_size; // C: return litSize on error
    };
    let new_size = estimate_compressed_size(&table, &counts, max_symbol_value);
    let h_size = entropy.huf_header_buf.len();

    // Check against repeating the previous CTable
    if repeat != RepeatMode::None {
        let old_size = prev_huf.map_or(usize::MAX, |p| {
            estimate_compressed_size(&p.table, &counts, max_symbol_value)
        });
        if old_size < lit_size && (old_size <= h_size + new_size || h_size + 12 >= lit_size) {
            // set_repeat: reuse the previous table
            let mut est = old_size;
            if !single_stream {
                est += 6;
            }
            return est + header;
        }
    }

    if new_size + h_size >= lit_size {
        return lit_size; // set_basic
    }
    // set_compressed
    let mut est = new_size;
    est += h_size; // hufDesSize
    if !single_stream {
        est += 6; // multi-stream huffman uses 6-byte jump table
    }
    est + header
}

/// Shared estimate-section context: the codes plus the per-section parameters
/// (FSE log/default metadata, bits table, strategy/bounds) and the mutable
/// size accumulators.
struct EstimateSectionCtx<'a> {
    codes: &'a [u8],
    max_code: usize,
    fse_log: u32,
    default_norm: &'a [i16],
    default_log: u32,
    bits_table: &'a [u8],
    default_allowed_limit: Option<usize>,
    prev_ctable: &'a CTable,
    initial_repeat: RepeatMode,
    strategy: Strategy,
    nb_seq: usize,
    fse_tables_size: &'a mut usize,
    section_size: &'a mut usize,
}

/// Per-section constants for an LL/OF/ML estimate (the parts that differ
/// between sections).
#[derive(Clone, Copy)]
struct SectionConsts {
    max_code: usize,
    fse_log: u32,
    default_norm: &'static [i16],
    default_log: u32,
    bits_table: &'static [u8],
    default_allowed_limit: Option<usize>,
}

/// Previous-block FSE table + repeat mode for one section (C `prevEntropy`).
struct PrevSection<'a> {
    ctable: &'a CTable,
    repeat: RepeatMode,
}

/// Mutable size accumulators shared by the three section estimates.
struct EstimateAccum<'a> {
    fse_tables_size: &'a mut usize,
    section_size: &'a mut usize,
}

fn estimate_section_for(
    consts: SectionConsts,
    codes: &[u8],
    prev: &PrevSection<'_>,
    strategy: Strategy,
    nb_seq: usize,
    accum: &mut EstimateAccum<'_>,
    entropy: &mut EntropyScratch,
) -> Result<(), Error> {
    estimate_section(
        &mut EstimateSectionCtx {
            codes,
            max_code: consts.max_code,
            fse_log: consts.fse_log,
            default_norm: consts.default_norm,
            default_log: consts.default_log,
            bits_table: consts.bits_table,
            default_allowed_limit: consts.default_allowed_limit,
            prev_ctable: prev.ctable,
            initial_repeat: prev.repeat,
            strategy,
            nb_seq,
            fse_tables_size: accum.fse_tables_size,
            section_size: accum.section_size,
        },
        entropy,
    )
}

const LL_SECTION_CONSTS: SectionConsts = SectionConsts {
    max_code: MAXLL,
    fse_log: LL_FSE_LOG,
    default_norm: LL_DEFAULT_NORM,
    default_log: LL_DEFAULT_LOG,
    bits_table: LL_BITS,
    default_allowed_limit: None,
};

const OF_SECTION_CONSTS: SectionConsts = SectionConsts {
    max_code: DEFAULTMAXOF,
    fse_log: OF_FSE_LOG,
    default_norm: OF_DEFAULT_NORM,
    default_log: OF_DEFAULT_LOG,
    bits_table: OF_BITS,
    default_allowed_limit: Some(DEFAULTMAXOF),
};

const ML_SECTION_CONSTS: SectionConsts = SectionConsts {
    max_code: MAXML,
    fse_log: ML_FSE_LOG,
    default_norm: ML_DEFAULT_NORM,
    default_log: ML_DEFAULT_LOG,
    bits_table: ML_BITS,
    default_allowed_limit: None,
};

/// Shared LL/ML/OF estimate skeleton: counts codes, selects the encoding
/// type, builds the FSE table/header and folds in the additional-bit cost.
fn estimate_section(
    ctx: &mut EstimateSectionCtx<'_>,
    entropy: &mut EntropyScratch,
) -> Result<(), Error> {
    let (count, max, most_frequent) = count_codes(ctx.codes, ctx.max_code)?;
    let count_slice = &count[..=max];
    let default_allowed = ctx.default_allowed_limit.is_none_or(|limit| max <= limit);
    let mut repeat = ctx.initial_repeat;
    let entropy_ctx = EntropyContext {
        count: count_slice,
        max,
        nb_seq: ctx.nb_seq,
        fse_log: ctx.fse_log,
        prev_ctable: ctx.prev_ctable,
        default_norm: ctx.default_norm,
        default_log: ctx.default_log,
    };
    let encoding_type = select_encoding_type(
        &entropy_ctx,
        &mut repeat,
        most_frequent,
        default_allowed,
        ctx.strategy,
        entropy,
    )?;
    let mut table = CTable::default();
    let size = build_fse_table(
        &entropy_ctx,
        encoding_type,
        ctx.codes,
        ctx.max_code,
        &mut table,
        entropy,
    )?;
    *ctx.fse_tables_size += size;
    let mut bits = match encoding_type {
        SymbolEncodingType::Basic => {
            cross_entropy_cost(ctx.default_norm, ctx.default_log, count_slice, max)
        }
        SymbolEncodingType::Rle => 0,
        SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
            fse_bit_cost(&table, count_slice, max)?
        }
    };
    bits += ctx
        .codes
        .iter()
        .map(|&c| usize::from(ctx.bits_table[usize::from(c)]))
        .sum::<usize>();
    *ctx.section_size += bits >> 3;
    Ok(())
}

/// Port of C `ZSTD_buildBlockEntropyStats_sequences` +
/// `ZSTD_estimateBlockSize_sequences`. Returns the estimated sequences
/// section size (header + table bytes + content, mirroring C's `writeEntropy=1`).
pub(crate) fn estimate_sequences(
    seqs: &[CompressSeq],
    prev_fse: &FseEntropy,
    strategy: Strategy,
    entropy: &mut EntropyScratch,
) -> Result<usize, Error> {
    let nb_seq = seqs.len();
    if nb_seq == 0 {
        // C: dummy stats (all types basic, zero size); estimate is the header only.
        return Ok(nb_seq_header_bytes(nb_seq));
    }

    let ll_codes: Vec<u8> = seqs.iter().map(|seq| llcode(seq.literals_length)).collect();
    let of_codes: Vec<u8> = seqs.iter().map(|seq| ofcode(seq.off_base)).collect();
    let ml_codes: Vec<u8> = seqs
        .iter()
        .map(|seq| {
            mlcode(
                seq.match_length
                    .saturating_sub(super::super::sequences::MINMATCH),
            )
        })
        .collect();

    let mut fse_tables_size = 0usize;
    let mut section_size = 0usize;

    // LL
    let mut accum = EstimateAccum {
        fse_tables_size: &mut fse_tables_size,
        section_size: &mut section_size,
    };
    estimate_section_for(
        LL_SECTION_CONSTS,
        &ll_codes,
        &PrevSection {
            ctable: &prev_fse.litlength_c_table,
            repeat: prev_fse.litlength_repeat_mode,
        },
        strategy,
        nb_seq,
        &mut accum,
        entropy,
    )?;

    // OF (defaultPolicy disallowed when max > DefaultMaxOff)
    estimate_section_for(
        OF_SECTION_CONSTS,
        &of_codes,
        &PrevSection {
            ctable: &prev_fse.offcode_c_table,
            repeat: prev_fse.offcode_repeat_mode,
        },
        strategy,
        nb_seq,
        &mut accum,
        entropy,
    )?;

    // ML
    estimate_section_for(
        ML_SECTION_CONSTS,
        &ml_codes,
        &PrevSection {
            ctable: &prev_fse.matchlength_c_table,
            repeat: prev_fse.matchlength_repeat_mode,
        },
        strategy,
        nb_seq,
        &mut accum,
        entropy,
    )?;

    // C: writeEntropy=1 (always) — add fseTablesSize, then the header.
    Ok(nb_seq_header_bytes(nb_seq) + section_size + fse_tables_size)
}

/// Port of C `ZSTD_estimateBlockSize` (literals + sequences + block header).
fn estimate_chunk(
    literals: &[u8],
    seqs: &[CompressSeq],
    params: &CParams,
    prev_huf: Option<&PrevHufTable>,
    prev_fse: &FseEntropy,
    entropy: &mut EntropyScratch,
) -> usize {
    let lit = estimate_literals_section(literals, prev_huf, params.strategy, entropy);
    let seq =
        estimate_sequences(seqs, prev_fse, params.strategy, entropy).unwrap_or(seqs.len() * 10);
    3 + lit + seq
}

/// Cumulative literal offsets: `prefix[i]` is the number of literal bytes
/// covered by sequences `[0, i)`. Writes into `out` (capacity reused).
pub(crate) fn literal_offsets(sequences: &[CompressSeq], out: &mut Vec<usize>) {
    out.clear();
    out.push(0usize);
    out.extend(sequences.iter().scan(0usize, |acc, seq| {
        *acc += seq.literals_length as usize;
        Some(*acc)
    }));
}

/// Literal bytes covered by sequences `[start_idx, end_idx)` (cumulative literals
/// before the chunk, relative to the chunk start) — a slice into the source.
pub(crate) fn literals_slice<'a>(
    literals: &'a [u8],
    prefix: &[usize],
    start_idx: usize,
    end_idx: usize,
) -> Result<&'a [u8], Error> {
    if start_idx > end_idx || end_idx >= prefix.len() {
        return Err(Error::InvalidArgument("literals_slice range out of bounds"));
    }
    let lit_start = prefix[start_idx];
    let lit_end = prefix[end_idx];
    if lit_start > lit_end || lit_end > literals.len() {
        return Err(Error::InvalidArgument(
            "literals_slice offsets out of bounds",
        ));
    }
    Ok(&literals[lit_start..lit_end])
}

pub(crate) struct BlockSplitCtx<'a> {
    pub(crate) sequences: &'a [CompressSeq],
    pub(crate) literals: &'a [u8],
    pub(crate) lit_prefix: &'a [usize],
    pub(crate) params: &'a CParams,
    pub(crate) prev_huf: Option<&'a PrevHufTable>,
    pub(crate) prev_fse: &'a FseEntropy,
}

pub(crate) fn derive_block_splits_helper(
    out: &mut Vec<usize>,
    start_idx: usize,
    end_idx: usize,
    ctx: &BlockSplitCtx<'_>,
    entropy: &mut EntropyScratch,
) -> Result<(), Error> {
    if end_idx - start_idx < MIN_SEQUENCES_BLOCK_SPLITTING || out.len() >= MAX_NB_BLOCK_SPLITS {
        return Ok(());
    }
    let mid_idx = usize::midpoint(start_idx, end_idx);
    let full_literals = literals_slice(ctx.literals, ctx.lit_prefix, start_idx, end_idx)?;
    let first_literals = literals_slice(ctx.literals, ctx.lit_prefix, start_idx, mid_idx)?;
    let second_literals = literals_slice(ctx.literals, ctx.lit_prefix, mid_idx, end_idx)?;
    let estimated_original = estimate_chunk(
        full_literals,
        &ctx.sequences[start_idx..end_idx],
        ctx.params,
        ctx.prev_huf,
        ctx.prev_fse,
        entropy,
    );
    let estimated_first = estimate_chunk(
        first_literals,
        &ctx.sequences[start_idx..mid_idx],
        ctx.params,
        ctx.prev_huf,
        ctx.prev_fse,
        entropy,
    );
    let estimated_second = estimate_chunk(
        second_literals,
        &ctx.sequences[mid_idx..end_idx],
        ctx.params,
        ctx.prev_huf,
        ctx.prev_fse,
        entropy,
    );
    if estimated_first + estimated_second < estimated_original {
        derive_block_splits_helper(out, start_idx, mid_idx, ctx, entropy)?;
        if out.len() >= MAX_NB_BLOCK_SPLITS {
            return Ok(());
        }
        out.push(mid_idx);
        derive_block_splits_helper(out, mid_idx, end_idx, ctx, entropy)?;
    }
    Ok(())
}

/// Inputs for `derive_block_splits` (C `ZSTD_deriveBlockSplits`).
pub(crate) struct DeriveBlockSplitsInput<'a> {
    pub(crate) sequences: &'a [CompressSeq],
    pub(crate) literals: &'a [u8],
    pub(crate) params: &'a CParams,
    pub(crate) prev_huf: Option<&'a PrevHufTable>,
    pub(crate) prev_fse: &'a FseEntropy,
    pub(crate) entropy: &'a mut EntropyScratch,
    pub(crate) splits_out: &'a mut Vec<usize>,
    pub(crate) lit_prefix_out: &'a mut Vec<usize>,
}

/// Port of C `ZSTD_deriveBlockSplits`. Returns the partition boundaries (split
/// sequence indices, ascending); the final boundary (`sequences.len()`) is
/// implied. Refuses to split when there are at most 4 sequences.
pub(crate) fn derive_block_splits(input: DeriveBlockSplitsInput<'_>) -> Result<(), Error> {
    let DeriveBlockSplitsInput {
        sequences,
        literals,
        params,
        prev_huf,
        prev_fse,
        entropy,
        splits_out,
        lit_prefix_out,
    } = input;
    let nb_seq = sequences.len();
    splits_out.clear();
    lit_prefix_out.clear();
    if nb_seq <= 4 {
        return Ok(());
    }
    literal_offsets(sequences, lit_prefix_out);
    let ctx = BlockSplitCtx {
        sequences,
        literals,
        lit_prefix: lit_prefix_out.as_slice(),
        params,
        prev_huf,
        prev_fse,
    };
    derive_block_splits_helper(splits_out, 0, nb_seq, &ctx, entropy)?;
    splits_out.truncate(MAX_NB_BLOCK_SPLITS);
    Ok(())
}
