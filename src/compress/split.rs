//! Post-block splitter (C reference `ZSTD_compressBlock_splitBlock`).
//!
//! When the strategy allows splitting (`strategy >= ZSTD_btopt && windowLog >= 17`)
//! the block is partitioned into sub-blocks that each encode independently.
//! The estimate is a heuristic mirroring the C constants: the literals section
//! is estimated from a fresh Huffman table, and the sequences section with the
//! basic cross-entropy cost model. It is used only to compare block sizes, never
//! to decide final output — output comes from the real encoding path.

use super::block::{
    EncodedLiteralSection, FrameShared, PrevHufTable, RLE_MAX_LENGTH, RepeatMode as HufRepeatMode,
    block_header_bytes, encode_compressed_body, encode_raw_block, encode_rle_block, min_gain,
};
use super::fse::CTable;
use super::huffman::{
    build_table as build_huf_table, estimate_compressed_size, optimal_huff_log, validate_c_table,
    write_header,
};
use super::params::{CParams, Strategy};
use super::sequences::RepeatMode as FseRepeatMode;
use super::sequences::{
    CompressSeq, DEFAULTMAXOF, LL_BITS, LL_DEFAULT_LOG, LL_DEFAULT_NORM, LL_FSE_LOG, LONGNBSEQ,
    MAXLL, MAXML, MAXOF, ML_BITS, ML_DEFAULT_LOG, ML_DEFAULT_NORM, ML_FSE_LOG, OF_DEFAULT_LOG,
    OF_DEFAULT_NORM, OF_FSE_LOG, SymbolEncodingType, ZSTD_REP_NUM, build_table as build_fse_table,
    count_codes, cross_entropy_cost, fse_bit_cost, llcode, mlcode, ofcode, select_encoding_type,
};
use crate::error::Error;

/// Minimum sequences per half of a block (C reference: `MIN_SEQUENCES_BLOCK_SPLITTING`).
const MIN_SEQUENCES_BLOCK_SPLITTING: usize = 300;
/// Maximum number of splits within one block (C reference: `ZSTD_MAX_NB_BLOCK_SPLITS`).
const MAX_NB_BLOCK_SPLITS: usize = 196;

pub(crate) const fn splitter_enabled(params: &CParams) -> bool {
    params.strategy.order() >= Strategy::BtOpt.order() && params.window_log >= 17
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

/// Builds the Huffman histogram for `literals` (mirrors C `HIST_countFast_wksp`).
fn histogram(literals: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &b in literals {
        counts[usize::from(b)] += 1;
    }
    counts
}

/// Port of C `ZSTD_buildBlockEntropyStats_literals` +
/// `ZSTD_estimateBlockSize_literal`. Returns the estimate of the literals
/// section (header + content, including `hufDesSize` when a fresh table is
/// emitted and multi-stream 6-byte jump table when needed), mirroring C.
fn estimate_literals_section(
    literals: &[u8],
    prev_huf: Option<&PrevHufTable>,
    strategy_order: u32,
) -> usize {
    let lit_size = literals.len();
    let header = 3usize + usize::from(lit_size >= 1024) + usize::from(lit_size >= 16384);
    let single_stream = lit_size < 256;

    // small ? don't even attempt compression (speed opt)
    let repeat = prev_huf.map_or(HufRepeatMode::None, |p| p.repeat_mode);
    let min_lit_size = if repeat == HufRepeatMode::Valid {
        6
    } else {
        63
    };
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
    if repeat == HufRepeatMode::Check {
        let valid = prev_huf.is_some_and(|p| validate_c_table(&p.table, &counts, max_symbol_value));
        if !valid {
            repeat = HufRepeatMode::None;
        }
    }

    // Build Huffman Tree
    let optimal_depth = strategy_order >= 8;
    let huff_log = optimal_huff_log(&counts, max_symbol_value, lit_size, 11, optimal_depth);
    let Ok(table) = build_huf_table(&counts, huff_log) else {
        return lit_size; // C: return litSize on error
    };
    let Ok(tree_header) = write_header(&table, 131_072) else {
        return lit_size; // C: return litSize on error
    };
    let new_size = estimate_compressed_size(&table, &counts, max_symbol_value);
    let h_size = tree_header.len();

    // Check against repeating the previous CTable
    if repeat != HufRepeatMode::None {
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

/// Port of C `ZSTD_buildBlockEntropyStats_sequences` +
/// `ZSTD_estimateBlockSize_sequences`. Returns the estimated sequences
/// section size (header + table bytes + content, mirroring C's `writeEntropy=1`).
#[expect(
    clippy::too_many_lines,
    reason = "mirrors ZSTD_buildBlockEntropyStats_sequences + ZSTD_estimateBlockSize_sequences one-to-one"
)]
fn estimate_sequences(seqs: &[CompressSeq], strategy: u32) -> Result<usize, Error> {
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
    {
        let (count, max, most_frequent) = count_codes(&ll_codes, MAXLL);
        let mut repeat = super::sequences::RepeatMode::None;
        let ll_type = select_encoding_type(
            &mut repeat,
            &count,
            max,
            most_frequent,
            nb_seq,
            LL_FSE_LOG,
            &CTable::empty(),
            LL_DEFAULT_NORM,
            LL_DEFAULT_LOG,
            true,
            strategy,
        )?;
        let mut table = CTable::empty();
        let mut header = Vec::new();
        let size = build_fse_table(
            ll_type,
            &count,
            max,
            &ll_codes,
            nb_seq,
            LL_FSE_LOG,
            LL_DEFAULT_NORM,
            LL_DEFAULT_LOG,
            MAXLL,
            &CTable::empty(),
            &mut table,
            &mut header,
        )?;
        fse_tables_size += size;
        let mut bits = match ll_type {
            SymbolEncodingType::Basic => {
                cross_entropy_cost(LL_DEFAULT_NORM, LL_DEFAULT_LOG, &count, max)
            }
            SymbolEncodingType::Rle => 0,
            SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
                fse_bit_cost(&table, &count, max)?
            }
        };
        bits += ll_codes
            .iter()
            .map(|&c| usize::from(LL_BITS[usize::from(c)]))
            .sum::<usize>();
        section_size += bits >> 3;
    }

    // OF (defaultPolicy disallowed when max > DefaultMaxOff)
    {
        let (count, max, most_frequent) = count_codes(&of_codes, MAXOF);
        let default_allowed = max <= DEFAULTMAXOF;
        let mut repeat = super::sequences::RepeatMode::None;
        let of_type = select_encoding_type(
            &mut repeat,
            &count,
            max,
            most_frequent,
            nb_seq,
            OF_FSE_LOG,
            &CTable::empty(),
            OF_DEFAULT_NORM,
            OF_DEFAULT_LOG,
            default_allowed,
            strategy,
        )?;
        let mut table = CTable::empty();
        let mut header = Vec::new();
        let size = build_fse_table(
            of_type,
            &count,
            max,
            &of_codes,
            nb_seq,
            OF_FSE_LOG,
            OF_DEFAULT_NORM,
            OF_DEFAULT_LOG,
            DEFAULTMAXOF,
            &CTable::empty(),
            &mut table,
            &mut header,
        )?;
        fse_tables_size += size;
        let mut bits = match of_type {
            SymbolEncodingType::Basic => {
                cross_entropy_cost(OF_DEFAULT_NORM, OF_DEFAULT_LOG, &count, max)
            }
            SymbolEncodingType::Rle => 0,
            SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
                fse_bit_cost(&table, &count, max)?
            }
        };
        // For offsets, offset code is also the number of additional bits.
        bits += of_codes.iter().map(|&c| usize::from(c)).sum::<usize>();
        section_size += bits >> 3;
    }

    // ML
    {
        let (count, max, most_frequent) = count_codes(&ml_codes, MAXML);
        let mut repeat = super::sequences::RepeatMode::None;
        let ml_type = select_encoding_type(
            &mut repeat,
            &count,
            max,
            most_frequent,
            nb_seq,
            ML_FSE_LOG,
            &CTable::empty(),
            ML_DEFAULT_NORM,
            ML_DEFAULT_LOG,
            true,
            strategy,
        )?;
        let mut table = CTable::empty();
        let mut header = Vec::new();
        let size = build_fse_table(
            ml_type,
            &count,
            max,
            &ml_codes,
            nb_seq,
            ML_FSE_LOG,
            ML_DEFAULT_NORM,
            ML_DEFAULT_LOG,
            MAXML,
            &CTable::empty(),
            &mut table,
            &mut header,
        )?;
        fse_tables_size += size;
        let mut bits = match ml_type {
            SymbolEncodingType::Basic => {
                cross_entropy_cost(ML_DEFAULT_NORM, ML_DEFAULT_LOG, &count, max)
            }
            SymbolEncodingType::Rle => 0,
            SymbolEncodingType::Compressed | SymbolEncodingType::Repeat => {
                fse_bit_cost(&table, &count, max)?
            }
        };
        bits += ml_codes
            .iter()
            .map(|&c| usize::from(ML_BITS[usize::from(c)]))
            .sum::<usize>();
        section_size += bits >> 3;
    }

    // C: writeEntropy=1 (always) — add fseTablesSize, then the header.
    Ok(nb_seq_header_bytes(nb_seq) + section_size + fse_tables_size)
}

/// Port of C `ZSTD_estimateBlockSize` (literals + sequences + block header).
fn estimate_chunk(
    literals: &[u8],
    seqs: &[CompressSeq],
    params: &CParams,
    prev_huf: Option<&PrevHufTable>,
) -> usize {
    let lit = estimate_literals_section(literals, prev_huf, u32::from(params.strategy.order()));
    let strategy = u32::from(params.strategy.order());
    let seq = estimate_sequences(seqs, strategy).unwrap_or(seqs.len() * 10);
    3 + lit + seq
}

/// Literal bytes covered by sequences `[start_idx, end_idx)` (cumulative literals
/// before the chunk, relative to the chunk start).
fn literals_slice(
    sequences: &[CompressSeq],
    literals: &[u8],
    start_idx: usize,
    end_idx: usize,
) -> Vec<u8> {
    let mut lit_start = 0usize;
    for (i, seq) in sequences.iter().enumerate() {
        if i >= start_idx {
            break;
        }
        lit_start += seq.literals_length as usize;
    }
    let lit_end = lit_start + count_seq_store_literals_bytes(&sequences[start_idx..end_idx]);
    if lit_start > literals.len() || lit_end > literals.len() {
        return Vec::new();
    }
    literals[lit_start..lit_end].to_vec()
}

fn derive_block_splits_helper(
    out: &mut Vec<usize>,
    start_idx: usize,
    end_idx: usize,
    sequences: &[CompressSeq],
    literals: &[u8],
    params: &CParams,
    prev_huf: Option<&PrevHufTable>,
) {
    if end_idx - start_idx < MIN_SEQUENCES_BLOCK_SPLITTING || out.len() >= MAX_NB_BLOCK_SPLITS {
        return;
    }
    let mid_idx = usize::midpoint(start_idx, end_idx);
    let full_literals = literals_slice(sequences, literals, start_idx, end_idx);
    let first_literals = literals_slice(sequences, literals, start_idx, mid_idx);
    let second_literals = literals_slice(sequences, literals, mid_idx, end_idx);
    let estimated_original = estimate_chunk(
        &full_literals,
        &sequences[start_idx..end_idx],
        params,
        prev_huf,
    );
    let estimated_first = estimate_chunk(
        &first_literals,
        &sequences[start_idx..mid_idx],
        params,
        prev_huf,
    );
    let estimated_second = estimate_chunk(
        &second_literals,
        &sequences[mid_idx..end_idx],
        params,
        prev_huf,
    );
    if estimated_first + estimated_second < estimated_original {
        derive_block_splits_helper(
            out, start_idx, mid_idx, sequences, literals, params, prev_huf,
        );
        if out.len() >= MAX_NB_BLOCK_SPLITS {
            return;
        }
        out.push(mid_idx);
        derive_block_splits_helper(out, mid_idx, end_idx, sequences, literals, params, prev_huf);
    }
}

/// Port of C `ZSTD_deriveBlockSplits`. Returns the partition boundaries (split
/// sequence indices, ascending); the final boundary (`sequences.len()`) is
/// implied. Refuses to split when there are at most 4 sequences.
fn derive_block_splits(
    sequences: &[CompressSeq],
    literals: &[u8],
    params: &CParams,
    prev_huf: Option<&PrevHufTable>,
) -> Vec<usize> {
    let nb_seq = sequences.len();
    if nb_seq <= 4 {
        return Vec::new();
    }
    let mut splits = Vec::new();
    derive_block_splits_helper(
        &mut splits,
        0,
        nb_seq,
        sequences,
        literals,
        params,
        prev_huf,
    );
    splits
}

const fn resolve_repcode_to_raw_offset(rep: &[u32; 3], off_base: u32, ll0: u32) -> u32 {
    let adjusted_rep_code = off_base - 1 + ll0;
    if adjusted_rep_code == ZSTD_REP_NUM {
        rep[0].wrapping_sub(1)
    } else {
        rep[adjusted_rep_code as usize]
    }
}

const fn update_rep(rep: &mut [u32; 3], off_base: u32, ll0: u32) {
    if off_base > ZSTD_REP_NUM {
        rep[2] = rep[1];
        rep[1] = rep[0];
        rep[0] = off_base - ZSTD_REP_NUM;
        return;
    }
    let rep_code = off_base - 1 + ll0;
    if rep_code == 0 {
        return;
    }
    let current_offset = if rep_code == ZSTD_REP_NUM {
        rep[0].wrapping_sub(1)
    } else {
        rep[rep_code as usize]
    };
    rep[2] = if rep_code >= 2 { rep[1] } else { rep[2] };
    rep[1] = rep[0];
    rep[0] = current_offset;
}

pub(crate) struct SplitBlockInput<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) last_block: bool,
    pub(crate) first_block: bool,
    pub(crate) params: CParams,
    pub(crate) literals: &'a [u8],
    pub(crate) sequences: &'a [CompressSeq],
}

fn make_partition_block(
    data: &[u8],
    section: &EncodedLiteralSection,
    body: &[u8],
    last_block: bool,
) -> Result<Vec<u8>, Error> {
    let compressed_len = body.len() + 3;
    let raw_len = data.len() + 3;
    if compressed_len < raw_len {
        let mut out = block_header_bytes(
            last_block,
            2,
            u32::try_from(section.size).map_err(|_| Error::InvalidBlock)?,
        );
        out.extend_from_slice(body);
        Ok(out)
    } else {
        Ok(encode_raw_block(data, last_block))
    }
}

fn carry_forward_fse(
    section: &EncodedLiteralSection,
    body_len: usize,
    data_len: usize,
    params: &CParams,
    shared: &mut FrameShared,
) {
    // C reference `ZSTD_compressSuperBlock`: confirm entropy tables only when the
    // compressed block actually beats the raw block by at least minGain.
    if body_len < data_len.saturating_sub(min_gain(data_len, params.strategy))
        && let Some(mut next) = section.next_fse.clone()
    {
        if next.offcode_repeat_mode == FseRepeatMode::Valid {
            next.offcode_repeat_mode = FseRepeatMode::Check;
        }
        if next.litlength_repeat_mode == FseRepeatMode::Check {
            next.litlength_repeat_mode = FseRepeatMode::Valid;
        }
        if next.matchlength_repeat_mode == FseRepeatMode::Check {
            next.matchlength_repeat_mode = FseRepeatMode::Valid;
        }
        shared.fse = next;
    }
}
/// Encode a partition that is not split-boundary-derived: a single block.
fn encode_single_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    max_block_size: usize,
    repaired: Vec<CompressSeq>,
) -> Result<Vec<u8>, Error> {
    let data = &input.frame[input.block_start..input.block_end];
    let mut body = Vec::new();
    let section = encode_compressed_body(
        data,
        input.literals,
        repaired,
        input.params,
        &mut body,
        shared.prev_huf.as_ref(),
        &shared.fse,
        max_block_size,
    )?;
    if let Some(table) = section.fresh_table.clone() {
        shared.prev_huf = Some(PrevHufTable {
            table,
            repeat_mode: HufRepeatMode::Check,
        });
    }
    carry_forward_fse(&section, body.len(), data.len(), &input.params, shared);
    make_partition_block(data, &section, &body, input.last_block)
}

struct PartitionState<'a> {
    out: &'a mut Vec<u8>,
    src_bytes_total: usize,
    partition_start: usize,
    d_rep: [u32; 3],
    c_rep: [u32; 3],
}

fn resolve_partition_repcodes(
    seqs: &mut [CompressSeq],
    d_rep: &mut [u32; 3],
    c_rep: &mut [u32; 3],
) {
    for seq in seqs.iter_mut() {
        let ll0 = u32::from(seq.literals_length == 0);
        let off_base = seq.off_base;
        if off_base == 0 || off_base > ZSTD_REP_NUM {
            // plain offset (or invalid); nothing to resolve
        } else {
            let d_raw = resolve_repcode_to_raw_offset(d_rep, off_base, ll0);
            let c_raw = resolve_repcode_to_raw_offset(c_rep, off_base, ll0);
            if d_raw != c_raw {
                seq.off_base = c_raw + ZSTD_REP_NUM;
            }
        }
        update_rep(d_rep, seq.off_base, ll0);
        update_rep(c_rep, off_base, ll0);
    }
}

fn encode_partition(
    input: &SplitBlockInput,
    state: &mut PartitionState,
    boundary: usize,
    last_partition: bool,
    shared: &mut FrameShared,
    max_block_size: usize,
) -> Result<(), Error> {
    let partition_start = state.partition_start;
    let partition_seqs = &input.sequences[partition_start..boundary];
    let partition_literals =
        literals_slice(input.sequences, input.literals, partition_start, boundary);
    let lit_bytes = count_seq_store_literals_bytes(partition_seqs);
    let match_bytes = count_seq_store_match_bytes(partition_seqs);
    let src_bytes_partition = lit_bytes + match_bytes;
    let partition_start_src = input.block_start + state.src_bytes_total;
    state.src_bytes_total += src_bytes_partition;
    // The final partition also covers any trailing literals not covered by
    // sequences (blockSize - srcBytesTotal).
    let partition_data_len = if last_partition {
        input.block_end - partition_start_src
    } else {
        src_bytes_partition
    };
    let partition_end_src = (partition_start_src + partition_data_len).min(input.block_end);
    let data = &input.frame[partition_start_src..partition_end_src];

    let d_rep_original = state.d_rep;
    let mut repaired = partition_seqs.to_vec();
    resolve_partition_repcodes(&mut repaired, &mut state.d_rep, &mut state.c_rep);

    let last_block_flag = last_partition && input.last_block;
    let mut body = Vec::new();
    let section = encode_compressed_body(
        data,
        &partition_literals,
        repaired,
        input.params,
        &mut body,
        shared.prev_huf.as_ref(),
        &shared.fse,
        max_block_size,
    );
    match section {
        Ok(section) => {
            let all_identical = data.iter().all(|&b| b == data[0]);
            if !input.first_block && section.size < RLE_MAX_LENGTH && all_identical {
                let rle_bytes = u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?;
                state.d_rep = d_rep_original;
                state
                    .out
                    .extend_from_slice(&encode_rle_block(data[0], rle_bytes, last_block_flag));
            } else {
                if let Some(table) = section.fresh_table.clone() {
                    shared.prev_huf = Some(PrevHufTable {
                        table,
                        repeat_mode: HufRepeatMode::Check,
                    });
                }
                carry_forward_fse(&section, body.len(), data.len(), &input.params, shared);
                let block = make_partition_block(data, &section, &body, last_block_flag)?;
                state.out.extend_from_slice(&block);
            }
        }
        Err(_) => {
            state.d_rep = d_rep_original;
            state
                .out
                .extend_from_slice(&encode_raw_block(data, last_block_flag));
        }
    }
    state.partition_start = boundary;
    Ok(())
}

/// Port of C `ZSTD_compressBlock_splitBlock`: splits the block into partitions
/// and encodes each independently. Returns the concatenated block bytes.
pub(crate) fn encode_split_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    max_block_size: usize,
) -> Result<Vec<u8>, Error> {
    let nb_seq = input.sequences.len();
    let splits = derive_block_splits(
        input.sequences,
        input.literals,
        &input.params,
        shared.prev_huf.as_ref(),
    );
    if splits.is_empty() {
        return encode_single_block(input, shared, max_block_size, input.sequences.to_vec());
    }

    let mut out = Vec::new();
    let mut boundaries = splits;
    boundaries.push(nb_seq);
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: [0, 0, 0],
        c_rep: [0, 0, 0],
    };
    for (i, &boundary) in boundaries.iter().enumerate() {
        let last_partition = i == boundaries.len() - 1;
        encode_partition(
            input,
            &mut state,
            boundary,
            last_partition,
            shared,
            max_block_size,
        )?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::params::params_for_level_with_window;
    use super::*;

    #[test]
    fn splitter_enabled_for_btopt_window_17() {
        let p = params_for_level_with_window(22, 1_048_576, 17).unwrap();
        assert!(splitter_enabled(&p));
    }

    #[test]
    fn splitter_disabled_for_btlazy2_window_17() {
        let p = params_for_level_with_window(10, 1_048_576, 17).unwrap();
        assert!(!splitter_enabled(&p));
    }

    #[test]
    fn splitter_disabled_for_narrow_window() {
        let p = params_for_level_with_window(22, 1_048_576, 16).unwrap();
        assert!(!splitter_enabled(&p));
    }

    #[test]
    fn derive_block_splits_refuses_few_sequences() {
        let seqs: Vec<CompressSeq> = (0..4)
            .map(|_| CompressSeq::plain(2, 4, 8).unwrap())
            .collect();
        let literals = vec![0u8; 8];
        let p = params_for_level_with_window(22, 1_048_576, 17).unwrap();
        assert_eq!(derive_block_splits(&seqs, &literals, &p, None).len(), 0);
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
        let p = params_for_level_with_window(22, 1_048_576, 17).unwrap();
        let splits = derive_block_splits(&seqs, &literals, &p, None);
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
}
