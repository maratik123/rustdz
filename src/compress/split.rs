//! Post-block splitter (C reference `ZSTD_compressBlock_splitBlock`).
//!
//! When the strategy allows splitting (`strategy >= ZSTD_btopt && windowLog >= 17`)
//! the block is partitioned into sub-blocks that each encode independently.
//! The estimate is a heuristic mirroring the C constants: the literals section
//! is estimated from a fresh Huffman table, and the sequences section with the
//! basic cross-entropy cost model. It is used only to compare block sizes, never
//! to decide final output — output comes from the real encoding path.

use super::block::{
    EncodeBodyCtx, EncodedLiteralSection, FrameShared, PrevHufTable, RLE_MAX_LENGTH,
    block_header_bytes, encode_compressed_body, encode_raw_block, encode_rle_block, min_gain,
};
use super::fse::CTable;
use super::histogram::histogram;
use super::huffman::{
    build_table as build_huf_table, estimate_compressed_size, optimal_huff_log, validate_c_table,
    write_header,
};
use super::params::CParams;
use super::sequences::{
    CompressSeq, DEFAULTMAXOF, EntropyContext, LL_DEFAULT_LOG, LONGNBSEQ, ML_DEFAULT_LOG,
    OF_DEFAULT_LOG, RepeatMode, SymbolEncodingType, build_table as build_fse_table, count_codes,
    cross_entropy_cost, demote_offcode_repeat_mode, fse_bit_cost, llcode, mlcode, ofcode,
    resolve_repcode_to_raw_offset, select_encoding_type, update_rep,
};
use crate::common::{REP_START_LEN, RepStartType};
use crate::compress::consts::{
    LL_FSE_LOG, MAX_NB_BLOCK_SPLITS, MAXLL, MAXML, MIN_SEQUENCES_BLOCK_SPLITTING, ML_FSE_LOG,
    OF_FSE_LOG,
};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_BITS, OF_DEFAULT_NORM,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::{BlockScratch, EntropyScratch, SequenceScratch};

pub(crate) fn splitter_enabled(params: &CParams) -> bool {
    params.strategy >= Strategy::BtOpt && params.window_log.get() >= 17
}

fn count_seq_store_literals_bytes(seqs: &[CompressSeq]) -> usize {
    seqs.iter().map(|s| s.literals_length as usize).sum()
}

fn count_seq_store_match_bytes(seqs: &[CompressSeq]) -> usize {
    seqs.iter().map(|s| s.match_length as usize).sum()
}

fn nb_seq_header_bytes(nb_seq: usize) -> usize {
    // C: 1 /* seqHead */ + 1 /* min seqSize size */ + (nbSeq >= 128) + (nbSeq >= LONGNBSEQ).
    2usize + usize::from(nb_seq >= 128) + usize::from(nb_seq >= LONGNBSEQ)
}

/// Port of C `ZSTD_buildBlockEntropyStats_literals` +
/// `ZSTD_estimateBlockSize_literal`. Returns the estimate of the literals
/// section (header + content, including `hufDesSize` when a fresh table is
/// emitted and multi-stream 6-byte jump table when needed), mirroring C.
fn estimate_literals_section(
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
    let Ok(()) = write_header(&table, 131_072, entropy) else {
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

fn estimate_section_for(
    consts: SectionConsts,
    codes: &[u8],
    strategy: Strategy,
    nb_seq: usize,
    fse_tables_size: &mut usize,
    section_size: &mut usize,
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
            strategy,
            nb_seq,
            fse_tables_size,
            section_size,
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
    let mut repeat = RepeatMode::None;
    let entropy_ctx = EntropyContext {
        count: count_slice,
        max,
        nb_seq: ctx.nb_seq,
        fse_log: ctx.fse_log,
        prev_ctable: &CTable::default(),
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
fn estimate_sequences(
    seqs: &[CompressSeq],
    strategy: Strategy,
    entropy: &mut EntropyScratch,
) -> Result<usize, Error> {
    let nb_seq = seqs.len();
    if nb_seq == 0 {
        // C: dummy stats (all types basic, zero size); estimate is the header only.
        return Ok(nb_seq_header_bytes(nb_seq));
    }

    let mut ll_codes = Vec::with_capacity(nb_seq);
    let mut of_codes = Vec::with_capacity(nb_seq);
    let mut ml_codes = Vec::with_capacity(nb_seq);
    for seq in seqs {
        ll_codes.push(llcode(seq.literals_length));
        of_codes.push(ofcode(seq.off_base));
        ml_codes.push(mlcode(
            seq.match_length.saturating_sub(super::sequences::MINMATCH),
        ));
    }

    let mut fse_tables_size = 0usize;
    let mut section_size = 0usize;

    // LL
    estimate_section_for(
        LL_SECTION_CONSTS,
        &ll_codes,
        strategy,
        nb_seq,
        &mut fse_tables_size,
        &mut section_size,
        entropy,
    )?;

    // OF (defaultPolicy disallowed when max > DefaultMaxOff)
    estimate_section_for(
        OF_SECTION_CONSTS,
        &of_codes,
        strategy,
        nb_seq,
        &mut fse_tables_size,
        &mut section_size,
        entropy,
    )?;

    // ML
    estimate_section_for(
        ML_SECTION_CONSTS,
        &ml_codes,
        strategy,
        nb_seq,
        &mut fse_tables_size,
        &mut section_size,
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
    entropy: &mut EntropyScratch,
) -> usize {
    let lit = estimate_literals_section(literals, prev_huf, params.strategy, entropy);
    let seq = estimate_sequences(seqs, params.strategy, entropy).unwrap_or(seqs.len() * 10);
    3 + lit + seq
}

/// Cumulative literal offsets: `prefix[i]` is the number of literal bytes
/// covered by sequences `[0, i)`. Writes into `out` (capacity reused).
fn literal_offsets(sequences: &[CompressSeq], out: &mut Vec<usize>) {
    out.clear();
    out.push(0usize);
    for seq in sequences {
        out.push(out.last().copied().unwrap_or(0) + seq.literals_length as usize);
    }
}

/// Literal bytes covered by sequences `[start_idx, end_idx)` (cumulative literals
/// before the chunk, relative to the chunk start) — a slice into the source.
fn literals_slice<'a>(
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

struct BlockSplitCtx<'a> {
    sequences: &'a [CompressSeq],
    literals: &'a [u8],
    lit_prefix: &'a [usize],
    params: &'a CParams,
    prev_huf: Option<&'a PrevHufTable>,
}

fn derive_block_splits_helper(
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
        entropy,
    );
    let estimated_first = estimate_chunk(
        first_literals,
        &ctx.sequences[start_idx..mid_idx],
        ctx.params,
        ctx.prev_huf,
        entropy,
    );
    let estimated_second = estimate_chunk(
        second_literals,
        &ctx.sequences[mid_idx..end_idx],
        ctx.params,
        ctx.prev_huf,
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

/// Port of C `ZSTD_deriveBlockSplits`. Returns the partition boundaries (split
/// sequence indices, ascending); the final boundary (`sequences.len()`) is
/// implied. Refuses to split when there are at most 4 sequences.
fn derive_block_splits(
    sequences: &[CompressSeq],
    literals: &[u8],
    params: &CParams,
    prev_huf: Option<&PrevHufTable>,
    entropy: &mut EntropyScratch,
    splits_out: &mut Vec<usize>,
    lit_prefix_out: &mut Vec<usize>,
) -> Result<(), Error> {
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
    };
    derive_block_splits_helper(splits_out, 0, nb_seq, &ctx, entropy)?;
    splits_out.truncate(MAX_NB_BLOCK_SPLITS);
    Ok(())
}

pub(crate) struct SplitBlockInput<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) last_block: bool,
    pub(crate) first_block: bool,
    pub(crate) params: CParams,
}

fn make_partition_block(
    section: &EncodedLiteralSection,
    body: &[u8],
    last_block: bool,
) -> Result<Vec<u8>, Error> {
    // Compressed only: callers emit raw/RLE blocks before calling this, mirroring
    // C `ZSTD_compressSeqStore_singleBlock` (0 -> raw, 1 -> RLE, else compressed).
    let mut out = block_header_bytes(
        last_block,
        2,
        u32::try_from(section.size).map_err(|_| Error::InvalidBlock)?,
    );
    out.extend_from_slice(body);
    Ok(out)
}

fn carry_forward_fse(section: &EncodedLiteralSection, shared: &mut FrameShared) {
    // C reference: entropy tables (prevCBlock/nextCBlock) are confirmed whenever
    // the partition produced a non-empty entropy section (`cSeqsSize != 0`),
    // regardless of the minGain-based size comparison.
    if let Some(next) = section.next_fse.clone() {
        shared.fse = next;
    }
    // C reference shared code after every block outcome: demote the carried offcode.
    demote_offcode_repeat_mode(&mut shared.fse);
}
/// Encode a partition that is not split-boundary-derived: a single block.
fn encode_single_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    block: &mut BlockScratch,
    max_block_size: usize,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<Vec<u8>, Error> {
    let saved_row_rep = shared.row_rep;
    let saved_next_to_update = shared.row_next_to_update;
    let data = &input.frame[input.block_start..input.block_end];
    block.block_body.clear();
    let literals = shared.matcher.literals_buf.as_slice();
    let sequences = shared.matcher.seqs.as_slice();
    let ctx = EncodeBodyCtx {
        params: input.params,
        prev_huf: shared.prev_huf.as_ref(),
        prev_fse: &shared.fse,
        max_block_size,
        entropy,
        sequences: seq_scratch,
    };
    let section =
        match encode_compressed_body(data, literals, sequences, &mut block.block_body, ctx) {
            Ok(section) => section,
            Err(e) => {
                shared.row_rep = saved_row_rep;
                shared.row_next_to_update = saved_next_to_update;
                return Err(e);
            }
        };
    // C `ZSTD_compressSeqStore_singleBlock`: RLE promotion (not first block),
    // then the minGain/raw fallback; entropy tables are confirmed only on the
    // compressed path.
    if !input.first_block && section.size < RLE_MAX_LENGTH && data.iter().all(|&b| b == data[0]) {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
        demote_offcode_repeat_mode(&mut shared.fse);
        return Ok(encode_rle_block(
            data[0],
            u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
            input.last_block,
        ));
    }
    if section.size
        >= data
            .len()
            .saturating_sub(min_gain(data.len(), input.params.strategy))
        || block.block_body.len() >= data.len()
    {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
        demote_offcode_repeat_mode(&mut shared.fse);
        return Ok(encode_raw_block(data, input.last_block));
    }
    if let Some(table) = section.fresh_table.clone() {
        shared.prev_huf = Some(PrevHufTable {
            table,
            repeat_mode: RepeatMode::Check,
        });
    }
    carry_forward_fse(&section, shared);
    let result = make_partition_block(&section, &block.block_body, input.last_block);
    if result.is_err() {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
    }
    result
}

struct PartitionState<'a> {
    out: &'a mut Vec<u8>,
    src_bytes_total: usize,
    partition_start: usize,
    d_rep: RepStartType,
    c_rep: RepStartType,
}

fn resolve_partition_repcodes(
    seqs: &mut [CompressSeq],
    d_rep: &mut RepStartType,
    c_rep: &mut RepStartType,
) {
    for seq in seqs.iter_mut() {
        let ll0 = u32::from(seq.literals_length == 0);
        let off_base = seq.off_base;
        if off_base == 0 || off_base > REP_START_LEN {
            // plain offset (or invalid); nothing to resolve
        } else {
            let d_raw = resolve_repcode_to_raw_offset(d_rep, off_base, ll0);
            let c_raw = resolve_repcode_to_raw_offset(c_rep, off_base, ll0);
            if d_raw != c_raw {
                seq.off_base = c_raw + REP_START_LEN;
            }
        }
        update_rep(d_rep, seq.off_base, ll0);
        update_rep(c_rep, off_base, ll0);
    }
}

/// Everything `encode_partition` needs beyond the block input: the running
/// partition state, scratch/refs, and the boundary it closes (the last
/// partition additionally wraps the trailing literals).
struct PartitionCtx<'a> {
    input: &'a SplitBlockInput<'a>,
    state: &'a mut PartitionState<'a>,
    boundary: usize,
    last_partition: bool,
    shared: &'a mut FrameShared,
    block: &'a mut BlockScratch,
    max_block_size: usize,
    entropy: &'a mut EntropyScratch,
    seq_scratch: &'a mut SequenceScratch,
}

fn encode_partition(ctx: &mut PartitionCtx<'_>) -> Result<RepStartType, Error> {
    let boundary = ctx.boundary;
    let last_partition = ctx.last_partition;
    let input = ctx.input;
    let partition_start = ctx.state.partition_start;
    let sequences = ctx.shared.matcher.seqs.as_slice();
    let partition_seqs = &sequences[partition_start..boundary];
    literal_offsets(sequences, &mut ctx.shared.matcher.literal_offsets);
    let lit_prefix = ctx.shared.matcher.literal_offsets.as_slice();
    // The final partition's literals extend to the end of the literals buffer
    // (C `ZSTD_deriveSeqStoreChunk`: for the last chunk `lit` stays at the
    // original end, including trailing literals not covered by sequences).
    let partition_literals = if last_partition {
        &ctx.shared.matcher.literals_buf[lit_prefix[partition_start]..]
    } else {
        literals_slice(
            ctx.shared.matcher.literals_buf.as_slice(),
            lit_prefix,
            partition_start,
            boundary,
        )?
    };
    let lit_bytes = count_seq_store_literals_bytes(partition_seqs);
    let match_bytes = count_seq_store_match_bytes(partition_seqs);
    let src_bytes_partition = lit_bytes + match_bytes;
    let partition_start_src = input.block_start + ctx.state.src_bytes_total;
    ctx.state.src_bytes_total += src_bytes_partition;
    // The final partition also covers any trailing literals not covered by
    // sequences (blockSize - srcBytesTotal).
    let partition_data_len = if last_partition {
        input.block_end - partition_start_src
    } else {
        src_bytes_partition
    };
    let partition_end_src = (partition_start_src + partition_data_len).min(input.block_end);
    let data = &input.frame[partition_start_src..partition_end_src];

    let d_rep_original = ctx.state.d_rep;
    ctx.block.repaired_seqs.clear();
    ctx.block.repaired_seqs.extend_from_slice(partition_seqs);
    resolve_partition_repcodes(
        &mut ctx.block.repaired_seqs,
        &mut ctx.state.d_rep,
        &mut ctx.state.c_rep,
    );

    let last_block_flag = last_partition && input.last_block;
    ctx.block.block_body.clear();
    let enc_ctx = EncodeBodyCtx {
        params: input.params,
        prev_huf: ctx.shared.prev_huf.as_ref(),
        prev_fse: &ctx.shared.fse,
        max_block_size: ctx.max_block_size,
        entropy: ctx.entropy,
        sequences: ctx.seq_scratch,
    };
    let section = encode_compressed_body(
        data,
        partition_literals,
        ctx.block.repaired_seqs.as_slice(),
        &mut ctx.block.block_body,
        enc_ctx,
    );
    match section {
        Ok(section) => {
            let all_identical = data.iter().all(|&b| b == data[0]);
            if !input.first_block && section.size < RLE_MAX_LENGTH && all_identical {
                // C reference (zstd_compress.c, ZSTD_compressSeqStore_singleBlock):
                // `cSeqsSize == 1` (RLE) branch sets `*dRep = dRepOriginal` and
                // returns without confirming the entropy tables; the shared offcode
                // demotion below applies to RLE as well.
                let rle_bytes = u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?;
                ctx.state.d_rep = d_rep_original;
                demote_offcode_repeat_mode(&mut ctx.shared.fse);
                ctx.state.out.extend_from_slice(&encode_rle_block(
                    data[0],
                    rle_bytes,
                    last_block_flag,
                ));
            } else if section.size
                >= data
                    .len()
                    .saturating_sub(min_gain(data.len(), input.params.strategy))
                || ctx.block.block_body.len() >= data.len()
            {
                // Raw fallback (C `ZSTD_entropyCompressSeqStore` returns 0 when
                // `cSize >= blockSize - minGain`): reset the simulated repcode
                // history and do not confirm the entropy tables.
                ctx.state.d_rep = d_rep_original;
                demote_offcode_repeat_mode(&mut ctx.shared.fse);
                ctx.state
                    .out
                    .extend_from_slice(&encode_raw_block(data, last_block_flag));
            } else {
                if let Some(table) = section.fresh_table.clone() {
                    ctx.shared.prev_huf = Some(PrevHufTable {
                        table,
                        repeat_mode: RepeatMode::Check,
                    });
                }
                carry_forward_fse(&section, ctx.shared);
                let block = make_partition_block(&section, &ctx.block.block_body, last_block_flag)?;
                ctx.state.out.extend_from_slice(&block);
            }
        }
        Err(_) => {
            ctx.state.d_rep = d_rep_original;
            demote_offcode_repeat_mode(&mut ctx.shared.fse);
            ctx.state
                .out
                .extend_from_slice(&encode_raw_block(data, last_block_flag));
        }
    }
    ctx.state.partition_start = boundary;
    Ok(ctx.state.d_rep)
}

/// Port of C `ZSTD_compressBlock_splitBlock`: splits the block into partitions
/// and encodes each independently. Returns the concatenated block bytes.
pub(crate) fn encode_split_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    block: &mut BlockScratch,
    max_block_size: usize,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<Vec<u8>, Error> {
    let nb_seq = shared.matcher.seqs.len();
    derive_block_splits(
        &shared.matcher.seqs,
        &shared.matcher.literals_buf,
        &input.params,
        shared.prev_huf.as_ref(),
        entropy,
        &mut shared.matcher.splits,
        &mut shared.matcher.literal_offsets,
    )?;
    let splits_len = shared.matcher.splits.len();
    if splits_len == 0 {
        return encode_single_block(input, shared, block, max_block_size, entropy, seq_scratch);
    }

    let mut out = Vec::new();
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: shared.row_rep,
        c_rep: shared.row_rep,
    };
    let splits = shared.matcher.splits.clone();
    let mut ctx = PartitionCtx {
        input,
        boundary: 0,
        last_partition: false,
        state: &mut state,
        shared,
        block,
        max_block_size,
        entropy,
        seq_scratch,
    };
    let splits_iter = splits.iter().copied();
    for boundary in splits_iter {
        ctx.boundary = boundary;
        ctx.last_partition = false;
        encode_partition(&mut ctx)?;
    }
    ctx.boundary = nb_seq;
    ctx.last_partition = true;
    let final_d_rep = encode_partition(&mut ctx)?;
    shared.row_rep = final_d_rep;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::params::params_for_level_and_size;
    use super::*;
    use crate::common::REP_START;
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
        derive_block_splits(
            &seqs,
            &literals,
            &p,
            None,
            &mut EntropyScratch::default(),
            &mut splits,
            &mut lit_prefix,
        )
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
        derive_block_splits(
            &seqs,
            &literals,
            &p,
            None,
            &mut entropy,
            &mut splits,
            &mut lit_prefix,
        )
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
        };
        let mut entropy = EntropyScratch::default();
        derive_block_splits_helper(&mut out, 0, seqs.len(), &ctx, &mut entropy).unwrap();
        assert!(!out.is_empty() && out.len() <= MAX_NB_BLOCK_SPLITS);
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
            frame: &data,
            block_start: 0,
            block_end: data.len(),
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
            frame: &data,
            block_start: 0,
            block_end: data.len(),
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
            frame: &data,
            block_start: 0,
            block_end: data.len(),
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
        assert!(
            !shared.matcher.splits.is_empty(),
            "split path must be taken"
        );
        let first_d_rep = shared.row_rep;
        assert_ne!(first_d_rep, [1, 4, 8], "final dRep must be written back");
        let second_input = SplitBlockInput {
            frame: &data,
            block_start: 0,
            block_end: data.len(),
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
        assert!(
            !shared.matcher.splits.is_empty(),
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
        let est = estimate_sequences(&[], Strategy::BtOpt, &mut EntropyScratch::default()).unwrap();
        assert_eq!(est, nb_seq_header_bytes(0));
    }

    #[test]
    fn estimate_sequences_with_seqs_nonzero() {
        let seqs = vec![
            CompressSeq::plain(1, 4, 8).unwrap(),
            CompressSeq::plain(3, 8, 12).unwrap(),
        ];
        let est =
            estimate_sequences(&seqs, Strategy::BtOpt, &mut EntropyScratch::default()).unwrap();
        assert!(est > nb_seq_header_bytes(2));
    }

    fn encode_partition_test(
        data: &[u8],
        seqs: Vec<CompressSeq>,
        literals: Vec<u8>,
        first_block: bool,
    ) -> Vec<u8> {
        let input = SplitBlockInput {
            frame: data,
            block_start: 0,
            block_end: data.len(),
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
            frame: data,
            block_start: 0,
            block_end: data.len(),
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
}
