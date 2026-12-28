//! Literal handling: raw literals, Huffman compression, and the literals
//! section emission for a compressed block body.

use super::header::min_gain;
use super::{EncodedLiteralSection, PrevHufTable};
use crate::compress::consts::BLOCKSIZE_MAX;
use crate::compress::histogram::histogram;
use crate::compress::huffman::{
    HuffmanTable, build_table, encode_stream, encode_stream_4, estimate_compressed_size,
    optimal_huff_log, validate_c_table, write_header,
};
use crate::compress::params::CParams;
use crate::compress::sequences::{CompressSeq, FseEntropy, RepeatMode, encode_sequences_section};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::{EntropyScratch, SequenceScratch};

pub(crate) fn write_raw_literals(out: &mut Vec<u8>, literals: &[u8]) -> Result<(), Error> {
    let src = literals.len();
    let fl_size = 1 + u8::from(src > 31) + u8::from(src > 4095);
    match fl_size {
        1 => out.push(u8::try_from(src << 3).map_err(|_| Error::InvalidBlock)?),
        2 => {
            let v = (1u32 << 2) | (u32::try_from(src).map_err(|_| Error::InvalidBlock)? << 4);
            out.extend_from_slice(&v.to_le_bytes()[..2]);
        }
        _ => {
            // The C reference writes a full LE32 (4 bytes) but then overwrites
            // the padding byte with the first literal, so effectively the
            // header is 3 bytes (2-2-20 bits).
            let v = (3u32 << 2) | (u32::try_from(src).map_err(|_| Error::InvalidBlock)? << 4);
            out.extend_from_slice(&v.to_le_bytes()[..3]);
        }
    }
    out.extend_from_slice(literals);
    Ok(())
}
pub(crate) fn literals_header_bytes(
    regenerated: u32,
    compressed: u32,
    single_stream: bool,
    h_type: u8,
) -> Result<Vec<u8>, Error> {
    // lhSize follows the C reference (ZSTD_compressLiterals): size_format is
    // derived from regenerated size only; the stream flag (bit 2) encodes the
    // 4-stream count for 10-bit headers. Bits 0-1 carry hType (2 = fresh, 3 = repeat).
    let (size_format, r_bits, c_bits) = if regenerated < 1024 {
        (u32::from(!single_stream), 10u32, 10u32)
    } else if regenerated < 16_384 {
        (2, 14, 14)
    } else if regenerated < 262_144 {
        (3, 18, 18)
    } else {
        return Err(Error::InvalidBlock);
    };
    let total_bits = 4 + r_bits + c_bits;
    let n_bytes = (total_bits as usize).div_ceil(8);
    let wide = u64::from(h_type)
        | (u64::from(size_format) << 2)
        | (u64::from(regenerated) << 4)
        | (u64::from(compressed) << (4 + r_bits));
    let bytes = wide.to_le_bytes();
    Ok(bytes[..n_bytes].to_vec())
}

/// Encodes the Huffman `CTable` header (weights) per C `HUF_writeCTable_wksp`.
/// Writes into `scratch.huf_header_buf`.
pub(crate) fn encode_huffman_tree_header(
    table: &HuffmanTable,
    scratch: &mut EntropyScratch,
) -> Result<(), Error> {
    write_header(table, BLOCKSIZE_MAX as usize, scratch)
}

fn encode_sequences_tail(
    sequences: &[CompressSeq],
    params: CParams,
    out: &mut Vec<u8>,
    prev: &FseEntropy,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<(FseEntropy, bool), Error> {
    {
        let store = &mut seq_scratch.seq_store;
        store.clear_keep_capacity();
        store.sequences.clear();
        store.sequences.extend_from_slice(sequences);
    }
    let mut next = FseEntropy::default();
    let (written, last_count_size) = encode_sequences_section(
        &mut seq_scratch.seq_store,
        prev,
        &mut next,
        params.strategy,
        out,
        entropy,
    )?;
    // Decline sentinel: `encode_sequences_section` returns 0 only on the
    // `last_count_size` guard (`nb_seq == 0` returns `out.len()` with
    // `last_count_size == 0`, so `last_count_size > 0` distinguishes it).
    Ok((next, written == 0 && last_count_size > 0))
}

fn raw_literals_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
    out: &mut Vec<u8>,
    prev_fse: &FseEntropy,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<EncodedLiteralSection, Error> {
    let start = out.len();
    write_raw_literals(out, literals)?;
    let (next_fse, declined) =
        encode_sequences_tail(sequences, params, out, prev_fse, entropy, seq_scratch)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
        declined,
    })
}

/// Inputs for the RLE literals section (single-symbol literals path).
struct RleLiteralSectionInput<'a> {
    out: &'a mut Vec<u8>,
    literals: &'a [u8],
    sequences: &'a [CompressSeq],
    params: CParams,
    src_size_u32: u32,
    prev_fse: &'a FseEntropy,
    entropy: &'a mut EntropyScratch,
    seq_scratch: &'a mut SequenceScratch,
}

fn encode_rle_literals_section(
    input: RleLiteralSectionInput<'_>,
) -> Result<EncodedLiteralSection, Error> {
    let RleLiteralSectionInput {
        out,
        literals,
        sequences,
        params,
        src_size_u32,
        prev_fse,
        entropy,
        seq_scratch,
    } = input;
    let fl_size = 1 + u8::from(src_size_u32 > 31) + u8::from(src_size_u32 > 4095);
    let start = out.len();
    match fl_size {
        1 => {
            out.push(1u8 + (u8::try_from(src_size_u32).map_err(|_| Error::InvalidBlock)? << 3));
        }
        fl_size => {
            let shift = if fl_size == 2 { 1 } else { 3 };
            let v = 1u32 + (shift << 2) + (src_size_u32 << 4);
            out.extend_from_slice(&v.to_le_bytes()[..fl_size.min(3) as usize]);
        }
    }
    out.push(literals[0]);
    let (next_fse, declined) =
        encode_sequences_tail(sequences, params, out, prev_fse, entropy, seq_scratch)?;
    Ok(EncodedLiteralSection {
        size: out.len() - start,
        fresh_table: None,
        next_fse: Some(next_fse),
        declined,
    })
}

pub(crate) fn encode_stream_with(
    single_stream: bool,
    table: &HuffmanTable,
    symbols: &[u8],
    entropy: &mut EntropyScratch,
) -> Result<(), Error> {
    if single_stream {
        encode_stream(table, symbols, &mut entropy.huf_stream_buf)
    } else {
        encode_stream_4(table, symbols, entropy)
    }
}

/// Heuristic outcome of the literals compression pass (mirrors
/// `HUF_compress_internal`): the stream length (bytes, written into the scratch
/// buffer by the caller) and a raw/RLE decision, or the fresh table retained
/// for the next block.
pub(crate) enum HufOutcome {
    /// Raw literals section (no stream).
    Raw,
    /// Single-symbol literals: RLE section.
    Rle,
    /// Reused previous table (hType=3); stream written into `entropy.huf_stream_buf`.
    Repeat {
        stream_len: usize,
        single_stream: bool,
    },
    /// Fresh table (hType=2); stream written into `entropy.huf_stream_buf` and the
    /// tree header into `entropy.huf_header_buf`.
    Fresh {
        table: Box<HuffmanTable>,
        stream_len: usize,
        tree_header_len: usize,
        single_stream: bool,
    },
}

fn num_sym(count: &[u32; 256]) -> u32 {
    count.iter().copied().max().unwrap_or(0)
}

pub(crate) fn huf_compress(
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
    prev_huf: Option<&PrevHufTable>,
    entropy: &mut EntropyScratch,
) -> Result<HufOutcome, Error> {
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    let lh_size = 3 + usize::from(src_size >= 1024) + usize::from(src_size >= 16_384);

    let mut repeat = prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let prev_table = prev_huf.map(|p| &p.table);

    let prefer_repeat = params.strategy < Strategy::Lazy && src_size <= 1024;
    let optimal_depth = params.strategy >= Strategy::BtUltra;
    let suspect_uncompressible = sequences.is_empty() || src_size / sequences.len() >= 20;
    let single_stream = if repeat == RepeatMode::Valid && lh_size == 3 {
        true
    } else {
        src_size < 256
    };

    // PreferRepeat && repeat == valid: early return reusing the table.
    if prefer_repeat
        && repeat == RepeatMode::Valid
        && let Some(outcome) = prefer_repeat_reuse(
            repeat,
            prefer_repeat,
            prev_table,
            single_stream,
            literals,
            entropy,
        )?
    {
        return Ok(outcome);
    }

    // suspectUncompressible: sample first/last 4096 bytes; if likely
    // incompressible, bail out raw (C `HUF_compress_internal`).
    if let Some(outcome) = suspect_uncompressible_raw(literals, src_size, suspect_uncompressible) {
        return Ok(outcome);
    }

    // Histogram.
    let counts = histogram(literals);

    let max_symbol_value = counts
        .iter()
        .rposition(|&c| c > 0)
        .ok_or(Error::InvalidBlock)?;
    let largest = num_sym(&counts);

    if largest == src_size_u32 {
        // Only one literal symbol: RLE section.
        return Ok(HufOutcome::Rle);
    }
    if largest <= u32::try_from(src_size >> 7).map_err(|_| Error::InvalidBlock)? + 4 {
        // Likely not compressible enough.
        return Ok(HufOutcome::Raw);
    }

    // Validate the previous table.
    if repeat == RepeatMode::Check {
        let ok = prev_table.is_some_and(|t| validate_c_table(t, &counts, max_symbol_value));
        if !ok {
            repeat = RepeatMode::None;
        }
    }

    // PreferRepeat && repeat != none: reuse the table.
    if prefer_repeat
        && repeat != RepeatMode::None
        && let Some(outcome) = prefer_repeat_reuse(
            repeat,
            prefer_repeat,
            prev_table,
            single_stream,
            literals,
            entropy,
        )?
    {
        return Ok(outcome);
    }

    fresh_table_or_repeat(
        FreshCtx {
            counts: &counts,
            max_symbol_value,
            src_size,
            optimal_depth,
            repeat,
            prev_table,
            single_stream,
            literals,
        },
        entropy,
    )
}

fn prefer_repeat_reuse(
    repeat: RepeatMode,
    prefer_repeat: bool,
    prev_table: Option<&HuffmanTable>,
    single_stream: bool,
    literals: &[u8],
    entropy: &mut EntropyScratch,
) -> Result<Option<HufOutcome>, Error> {
    if !(prefer_repeat && repeat != RepeatMode::None) {
        return Ok(None);
    }
    let table = prev_table.ok_or(Error::InvalidBlock)?;
    encode_stream_with(single_stream, table, literals, entropy)?;
    Ok(Some(HufOutcome::Repeat {
        stream_len: entropy.huf_stream_buf.len(),
        single_stream,
    }))
}

fn suspect_uncompressible_raw(
    literals: &[u8],
    src_size: usize,
    suspect: bool,
) -> Option<HufOutcome> {
    if !suspect || src_size < 40960 {
        return None;
    }
    let first = histogram(&literals[..4096]);
    let last = histogram(&literals[src_size - 4096..]);
    let largest_begin = num_sym(&first);
    let largest_end = num_sym(&last);
    if largest_begin + largest_end <= ((2 * 4096) >> 7) + 4 {
        return Some(HufOutcome::Raw);
    }
    None
}

#[derive(Clone, Copy)]
struct FreshCtx<'a> {
    counts: &'a [u32; 256],
    max_symbol_value: usize,
    src_size: usize,
    optimal_depth: bool,
    repeat: RepeatMode,
    prev_table: Option<&'a HuffmanTable>,
    single_stream: bool,
    literals: &'a [u8],
}

fn fresh_table_or_repeat(
    ctx: FreshCtx<'_>,
    entropy: &mut EntropyScratch,
) -> Result<HufOutcome, Error> {
    let FreshCtx {
        counts,
        max_symbol_value,
        src_size,
        optimal_depth,
        repeat,
        prev_table,
        single_stream,
        literals,
    } = ctx;
    // Build the fresh table.
    let huff_log = optimal_huff_log(
        counts,
        max_symbol_value,
        src_size,
        11,
        optimal_depth,
        entropy,
    );
    let table = build_table(counts, huff_log)?;

    encode_huffman_tree_header(&table, entropy)?;
    let h_size = entropy.huf_header_buf.len();
    let new_size = estimate_compressed_size(&table, counts, max_symbol_value);

    if repeat != RepeatMode::None {
        let old_size = prev_table.map_or(usize::MAX, |t| {
            estimate_compressed_size(t, counts, max_symbol_value)
        });
        if old_size <= h_size + new_size || h_size + 12 >= src_size {
            let table = prev_table.ok_or(Error::InvalidBlock)?;
            encode_stream_with(single_stream, table, literals, entropy)?;
            return Ok(HufOutcome::Repeat {
                stream_len: entropy.huf_stream_buf.len(),
                single_stream,
            });
        }
    }

    // Fresh table: write header into the stream buffer, then encode.
    if h_size + 12 >= src_size {
        return Ok(HufOutcome::Raw);
    }
    encode_stream_with(single_stream, &table, literals, entropy)?;
    Ok(HufOutcome::Fresh {
        table: Box::new(table),
        stream_len: entropy.huf_stream_buf.len(),
        tree_header_len: entropy.huf_header_buf.len(),
        single_stream,
    })
}

/// Context for one compressed-body encoding: block params, previous entropy
/// state, and the size cap. Callers pass sequences and literals directly.
pub(crate) struct EncodeBodyCtx<'a> {
    pub params: CParams,
    pub prev_huf: Option<&'a PrevHufTable>,
    pub prev_fse: &'a FseEntropy,
    pub max_block_size: usize,
    pub entropy: &'a mut EntropyScratch,
    pub sequences: &'a mut SequenceScratch,
}

fn raw_fallback_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    ctx: &mut EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
) -> Result<EncodedLiteralSection, Error> {
    raw_literals_section(
        literals,
        sequences,
        ctx.params,
        out,
        ctx.prev_fse,
        &mut *ctx.entropy,
        &mut *ctx.sequences,
    )
}

fn c_lit_size_of(outcome: &HufOutcome) -> Result<u32, Error> {
    match outcome {
        HufOutcome::Raw => Ok(0),
        HufOutcome::Rle => Ok(1),
        HufOutcome::Repeat { stream_len, .. } => {
            u32::try_from(*stream_len).map_err(|_| Error::InvalidBlock)
        }
        HufOutcome::Fresh {
            stream_len,
            tree_header_len,
            ..
        } => u32::try_from(*tree_header_len + *stream_len).map_err(|_| Error::InvalidBlock),
    }
}

/// Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
fn single_symbol_rle_section(
    literals: &[u8],
    sequences: &[CompressSeq],
    c_lit_size: u32,
    src_size: usize,
    src_size_u32: u32,
    ctx: &mut EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
) -> Result<Option<EncodedLiteralSection>, Error> {
    if c_lit_size != 1 {
        return Ok(None);
    }
    let all_identical = literals.iter().all(|&b| b == literals[0]);
    if src_size >= 8 || all_identical {
        return encode_rle_literals_section(RleLiteralSectionInput {
            out,
            literals,
            sequences,
            params: ctx.params,
            src_size_u32,
            prev_fse: ctx.prev_fse,
            entropy: &mut *ctx.entropy,
            seq_scratch: &mut *ctx.sequences,
        })
        .map(Some);
    }
    Ok(None)
}

/// Writes the literals header + stream for a Repeat/Fresh outcome; returns the
/// fresh table carried forward when the table was rebuilt.
fn emit_stream_section(
    outcome: HufOutcome,
    ctx: &EncodeBodyCtx<'_>,
    out: &mut Vec<u8>,
    src_size_u32: u32,
) -> Result<Option<HuffmanTable>, Error> {
    let mut fresh_table = None;
    match outcome {
        HufOutcome::Raw => {
            unreachable!("minGain already rejects a raw literals section (cLitSize == 0)")
        }
        HufOutcome::Rle => unreachable!("single-symbol literals already emitted the RLE section"),
        HufOutcome::Repeat {
            stream_len,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(stream_len).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                3,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&ctx.entropy.huf_stream_buf[..stream_len]);
        }
        HufOutcome::Fresh {
            table,
            stream_len,
            tree_header_len,
            single_stream,
        } => {
            let lit_header = literals_header_bytes(
                src_size_u32,
                u32::try_from(tree_header_len + stream_len).map_err(|_| Error::InvalidBlock)?,
                single_stream,
                2,
            )?;
            out.extend_from_slice(&lit_header);
            out.extend_from_slice(&ctx.entropy.huf_header_buf[..tree_header_len]);
            out.extend_from_slice(&ctx.entropy.huf_stream_buf[..stream_len]);
            fresh_table = Some(*table);
        }
    }
    Ok(fresh_table)
}

pub(crate) fn encode_compressed_body(
    data: &[u8],
    literals: &[u8],
    sequences: &[CompressSeq],
    out: &mut Vec<u8>,
    ctx: EncodeBodyCtx<'_>,
) -> Result<EncodedLiteralSection, Error> {
    if data.is_empty() {
        return Err(Error::InvalidBlock);
    }
    encode_literals_body(literals, sequences, out, ctx)
}

/// Literals + sequences section without a source slice (external-sequence
/// blocks have no regenerated source to check emptiness against).
pub(crate) fn encode_literals_body(
    literals: &[u8],
    sequences: &[CompressSeq],
    out: &mut Vec<u8>,
    mut ctx: EncodeBodyCtx<'_>,
) -> Result<EncodedLiteralSection, Error> {
    let ctx = &mut ctx;
    let src_size = literals.len();
    let src_size_u32 = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    // minLiteralsToCompress (C `ZSTD_minLiteralsToCompress`).
    let shift = match ctx.params.strategy {
        Strategy::BtOpt => 2,
        Strategy::BtUltra => 1,
        Strategy::BtUltra2 => 0,
        _ => 3,
    };
    let repeat = ctx.prev_huf.map_or(RepeatMode::None, |p| p.repeat_mode);
    let mintc = if repeat == RepeatMode::Valid {
        6
    } else {
        8usize << shift
    };
    if src_size < mintc {
        return raw_fallback_section(literals, sequences, ctx, out);
    }

    let outcome = huf_compress(
        literals,
        sequences,
        ctx.params,
        ctx.prev_huf,
        &mut *ctx.entropy,
    )?;
    let c_lit_size = c_lit_size_of(&outcome)?;

    // minGain check (C `ZSTD_compressLiterals`): emit raw when the section
    // does not beat the raw literals section.
    let min_gain_c = min_gain(src_size, ctx.params.strategy);
    if c_lit_size == 0 || c_lit_size as usize >= src_size.saturating_sub(min_gain_c) {
        return raw_fallback_section(literals, sequences, ctx, out);
    }

    // Single-symbol literals: RLE section (C `ZSTD_compressRleLiteralsBlock`).
    if let Some(section) = single_symbol_rle_section(
        literals,
        sequences,
        c_lit_size,
        src_size,
        src_size_u32,
        ctx,
        out,
    )? {
        return Ok(section);
    }

    let start = out.len();
    let fresh_table = emit_stream_section(outcome, ctx, out, src_size_u32)?;
    let (next_fse, declined) = encode_sequences_tail(
        sequences,
        ctx.params,
        out,
        ctx.prev_fse,
        &mut *ctx.entropy,
        &mut *ctx.sequences,
    )?;
    let size = out.len() - start;
    if size > ctx.max_block_size {
        return Err(Error::InvalidBlock);
    }
    Ok(EncodedLiteralSection {
        size,
        fresh_table,
        next_fse: Some(next_fse),
        declined,
    })
}
