//! Sub-block encoding for super-blocks.

use super::entropy::{
    EntropyCTables, EntropyMetadata, FseMetadata, HufMetadata, needs_sequence_entropy_tables,
};
use super::estimate::{
    BYTESCALE, EntropyWriteFlags, SubBlockSizeInput, count_literals, estimate_sub_block_size,
    seq_decompressed_size, seq_length, size_block_sequences,
};
use crate::common::RepStartType;
use crate::compress::block::{block_header_bytes, encode_stream_with, write_raw_literals};
use crate::compress::consts::{MAXLL, MAXML};
use crate::compress::huffman::HuffmanTable;
use crate::compress::sequences::{
    CompressSeq, FseEntropy, LongLengthType, SeqStore, SymbolEncodingType, encode_sequences_body,
    llcode, mlcode, ofcode, update_rep,
};
use crate::error::Error;
use crate::workspace::EntropyScratch;

pub(crate) const TARGET_CBLOCK_SIZE_MIN: usize = 1340;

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
pub(crate) fn is_rle(data: &[u8]) -> bool {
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
pub(crate) const fn maybe_rle(seqs: &[CompressSeq], nb_lits: usize) -> bool {
    seqs.len() < 4 && nb_lits < 10
}
