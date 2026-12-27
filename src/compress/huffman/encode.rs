//! Huffman header writing and literals encoding.

use super::tree::{HUF_SYMBOLVALUE_MAX, HuffmanTable, build_table};
use crate::common::highbit32;
use crate::compress::consts::{
    BLOCKSIZE_MAX, FSE_DEFAULT_TABLELOG, FSE_MAX_TABLELOG, FSE_MIN_TABLELOG,
};
use crate::compress::fse::{
    build_c_table, compress_using_c_table, normalize_count, optimal_table_log, write_ncount_body,
};
use crate::error::Error;
use crate::workspace::EntropyScratch;

/// Mirrors C `HUF_writeCTable_wksp` (`maxSymbolValue <= 128` or FSE-compressed path).
///
/// Returns the Huffman table description header bytes: either a FSE-compressed
/// weight stream (`op[0] = hSize`, followed by hSize bytes) or the raw 4-bit
/// values with `op[0] = 128 + maxSymbolValue - 1`.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the table cannot be represented (e.g.
/// maxSymbolValue > 128 with the raw path, or both paths fail).
pub(crate) fn write_header(
    table: &HuffmanTable,
    max_dst_size: usize,
    scratch: &mut EntropyScratch,
) -> Result<(), Error> {
    const MAX_FSE_TABLELOG_FOR_HUFF_HEADER: u8 = 6;
    const MAX_WEIGHTS: usize = 13; // HUF_TABLELOG_MAX + 1

    let max_symbol_value = table.max_symbol_value().ok_or(Error::InvalidHuffmanTable)?;
    if max_symbol_value > HUF_SYMBOLVALUE_MAX {
        return Err(Error::InvalidHuffmanTable);
    }
    if max_dst_size < 1 {
        return Err(Error::InvalidHuffmanTable);
    }

    // weights[n] for n in 0..maxSymbolValue (C: wksp->huffWeight).
    // Weight 0 for absent symbols (bitsToWeight[0] = 0).
    let weights = table.weights();

    // FSE-compressed path.
    {
        let mut count = [0u32; MAX_WEIGHTS];
        for &w in weights.iter().take(max_symbol_value) {
            let w = usize::from(w);
            count[w] += 1;
        }
        let largest_present = count
            .iter()
            .rposition(|&c| c > 0)
            .ok_or(Error::InvalidHuffmanTable)?;
        let largest_count = count.iter().copied().max().unwrap_or(0);
        let wt_size = max_symbol_value;
        if wt_size > 1
            && largest_count > 1
            && largest_count != u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?
        {
            let table_log = optimal_table_log(
                MAX_FSE_TABLELOG_FOR_HUFF_HEADER.into(),
                u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?,
                u32::try_from(largest_present).map_err(|_| Error::InvalidHuffmanTable)?,
            );
            normalize_count(
                &mut scratch.fse_normalized,
                &count,
                largest_present,
                u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?,
                table_log,
                false,
            )?;
            write_ncount_body(
                &mut scratch.huf_stream_temp,
                &scratch.fse_normalized,
                largest_present,
                table_log,
            )?;
            build_c_table(
                &scratch.fse_normalized,
                largest_present,
                table_log,
                &mut scratch.fse_ct,
                &mut scratch.fse_cumul,
                &mut scratch.fse_table_symbol,
                &mut scratch.fse_cumul_copy,
            )?;
            let fse_len = compress_using_c_table(
                &weights[..wt_size],
                &scratch.fse_ct,
                true,
                &mut scratch.huf_stream_buf,
            )?;
            // hSize = FSE stream size (ncount header + encoded symbols)
            let h_size = scratch.huf_stream_temp.len() + fse_len;
            if h_size > 1 && h_size < max_symbol_value / 2 {
                scratch.huf_header_buf.clear();
                scratch
                    .huf_header_buf
                    .push(u8::try_from(h_size).map_err(|_| Error::InvalidHuffmanTable)?);
                scratch
                    .huf_header_buf
                    .extend_from_slice(&scratch.huf_stream_temp);
                scratch
                    .huf_header_buf
                    .extend_from_slice(&scratch.huf_stream_buf[..fse_len]);
                return Ok(());
            }
        }
    }

    // Raw 4-bit path.
    if max_symbol_value > (256 - 128) {
        return Err(Error::InvalidHuffmanTable);
    }
    if max_symbol_value.div_ceil(2) + 1 > max_dst_size {
        return Err(Error::InvalidHuffmanTable);
    }
    scratch.huf_header_buf.clear();
    scratch
        .huf_header_buf
        .reserve(max_symbol_value.div_ceil(2) + 1);
    scratch
        .huf_header_buf
        .push(128 + u8::try_from(max_symbol_value - 1).map_err(|_| Error::InvalidHuffmanTable)?);
    for n in (0..max_symbol_value).step_by(2) {
        let w0 = weights[n] << 4;
        let w1 = if n + 1 < max_symbol_value {
            weights[n + 1]
        } else {
            0
        } & 0x0F;
        scratch.huf_header_buf.push(w0 | w1);
    }
    Ok(())
}

/// Number of distinct symbols present (all entries with count != 0).
/// Mirrors C `HUF_cardinality`.
pub(crate) fn cardinality(count: &[u32], max_symbol_value: usize) -> u32 {
    let mut cardinality = 0u32;
    for &c in count.iter().take(max_symbol_value + 1) {
        if c != 0 {
            cardinality += 1;
        }
    }
    cardinality
}

/// Minimum Huffman table log for a symbol cardinality (`highbit32 + 1`).
/// Mirrors C `HUF_minTableLog`.
pub(crate) const fn min_table_log(symbol_cardinality: u32) -> u32 {
    highbit32(symbol_cardinality) + 1
}

/// Estimated compressed size in bytes for a table over `count`
/// (`sum(nbBits * count) >> 3`). Mirrors C `HUF_estimateCompressedSize`.
pub(crate) fn estimate_compressed_size(
    table: &HuffmanTable,
    count: &[u32],
    max_symbol_value: usize,
) -> usize {
    let mut nb_bits = 0u64;
    let max_bits = u32::from(table.max_bits);
    for (n, &count_s) in count.iter().enumerate().take(max_symbol_value + 1) {
        let w = table.weights[n];
        if w == 0 {
            continue;
        }
        let nb_bits_sym = max_bits + 1 - u32::from(w);
        nb_bits += u64::from(nb_bits_sym) * u64::from(count_s);
    }
    (nb_bits >> 3) as usize
}

/// Validates a table against a histogram: the header's maxSymbolValue must be
/// at least `max_symbol_value`, and every symbol with count != 0 must be tabled.
/// Mirrors C `HUF_validateCTable`.
pub(crate) fn validate_c_table(
    table: &HuffmanTable,
    count: &[u32],
    max_symbol_value: usize,
) -> bool {
    // C returns false when the header maxSymbolValue is smaller than expected.
    let header_max = table.max_symbol_value().unwrap_or(usize::MAX);
    if header_max < max_symbol_value {
        return false;
    }
    for (n, &count_s) in count.iter().enumerate().take(max_symbol_value + 1) {
        if count_s != 0 && table.weights[n] == 0 {
            return false;
        }
    }
    true
}

/// Chooses the Huffman table log (C: `HUF_optimalTableLog`). For strategies at
/// or above `BtUltra` (`HUF_flags_optimalDepth`), probes each candidate log and
/// keeps the one minimising the estimated total size (compressed size estimate
/// plus header). Otherwise, uses the FSE heuristic `FSE_optimalTableLog_internal`.
pub(crate) fn optimal_huff_log(
    counts: &[u32; 256],
    max_symbol_value: usize,
    src_size: usize,
    max_table_log: u8,
    optimal_depth: bool,
    scratch: &mut EntropyScratch,
) -> u8 {
    let max_table_log_u32 = u32::from(max_table_log);
    if !optimal_depth {
        // FSE_optimalTableLog_internal(maxTableLog, srcSize, maxSymbolValue, 1)
        let src_size_u32 = u32::try_from(src_size).unwrap_or(u32::MAX);
        let max_bits_src = highbit32(src_size_u32.saturating_sub(1)).saturating_sub(1);
        let min_bits_src = highbit32(src_size_u32) + 1;
        let min_bits_symbols = highbit32(u32::try_from(max_symbol_value).unwrap_or(u32::MAX)) + 2;
        let min_bits = min_bits_src.min(min_bits_symbols);
        let mut table_log = max_table_log_u32;
        if table_log == 0 {
            table_log = u32::from(FSE_DEFAULT_TABLELOG);
        }
        if max_bits_src < table_log {
            table_log = max_bits_src;
        }
        if min_bits > table_log {
            table_log = min_bits;
        }
        table_log = table_log.clamp(u32::from(FSE_MIN_TABLELOG), u32::from(FSE_MAX_TABLELOG));
        return u8::try_from(table_log).unwrap_or(u8::MAX);
    }

    let symb_cardinality = cardinality(counts, max_symbol_value);
    let min_table_log = min_table_log(symb_cardinality);
    let mut opt_size = usize::MAX - 1;
    let mut opt_log = max_table_log_u32;
    for guess in min_table_log..=max_table_log_u32 {
        let Ok(table) = build_table(counts, u8::try_from(guess).unwrap_or(u8::MAX)) else {
            continue;
        };
        let max_bits = u32::from(table.max_bits);
        if max_bits < guess && guess > min_table_log {
            break;
        }
        let Ok(()) = write_header(&table, BLOCKSIZE_MAX as usize, scratch) else {
            continue;
        };
        let h_size = scratch.huf_header_buf.len();
        let new_size = estimate_compressed_size(&table, counts, max_symbol_value) + h_size;
        if new_size > opt_size + 1 {
            break;
        }
        if new_size < opt_size {
            opt_size = new_size;
            opt_log = guess;
        }
    }
    u8::try_from(opt_log).unwrap_or(u8::MAX)
}

/// Writes the committed byte/bit-container state to `out[*pos..]`, advancing
/// `pos` by the number of bytes written.
fn flush_into(container: &mut u64, bit_pos: &mut u32, out: &mut [u8], pos: &mut usize) {
    let byte_count = usize::try_from(*bit_pos / 8).unwrap_or(0);
    let bytes = container.to_le_bytes();
    out[*pos..*pos + byte_count].copy_from_slice(&bytes[..byte_count]);
    *pos += byte_count;
    *bit_pos -= u32::try_from(byte_count).unwrap_or(0) * 8;
    if byte_count >= 8 {
        *container = 0;
    } else {
        *container >>= byte_count * 8;
    }
}

/// Encodes the symbols (reversed order) into the pre-sized slice `out`,
/// advancing `pos`. One 64-bit flush per 4-symbol chunk (max 48 bits per chunk
/// with the 7 leftover bits already in container, or 49 bits + endMark = 50).
fn encode_into(
    table: &HuffmanTable,
    symbols: &[u8],
    out: &mut [u8],
    pos: &mut usize,
) -> Result<(), Error> {
    let weights = &table.weights;
    let codes = &table.codes;
    let max_bits = u32::from(table.max_bits);
    let mut container: u64 = 0;
    let mut bit_pos: u32 = 0;

    let emit = |sym: u8, container: &mut u64, bit_pos: &mut u32| -> Result<(), Error> {
        let weight = weights[usize::from(sym)];
        if weight == 0 {
            return Err(Error::InvalidHuffmanCode);
        }
        let nb_bits = max_bits + 1 - u32::from(weight);
        *container |= u64::from(codes[usize::from(sym)]) << *bit_pos;
        *bit_pos += nb_bits;
        Ok(())
    };

    let (rem, chunks) = symbols.as_rchunks::<4>();
    for chunk in chunks.iter().rev() {
        for &sym in chunk.iter().rev() {
            emit(sym, &mut container, &mut bit_pos)?;
        }
        flush_into(&mut container, &mut bit_pos, out, pos);
    }
    for &sym in rem.iter().rev() {
        emit(sym, &mut container, &mut bit_pos)?;
    }
    container |= 1u64 << bit_pos;
    bit_pos += 1;
    flush_into(&mut container, &mut bit_pos, out, pos);
    if !bit_pos.is_multiple_of(8) {
        let byte = u8::try_from(container & 0xFF).map_err(|_| Error::UnexpectedEof)?;
        out[*pos] = byte;
        *pos += 1;
    }
    Ok(())
}

/// Encodes `symbols` into `bytes`.
///
/// Mirrors the order of the C implementation (the tail byte sequence is encoded
/// with an endMark bit) and relies on the fixed-size `HuffmanTable` arrays so
/// that the output buffer can be pre-sized once.
///
/// # Errors
/// Returns `InvalidHuffmanCode` if a symbol is not present in the table, or
/// `UnexpectedEof` on a truncated byte write.
pub(crate) fn encode_stream(
    table: &HuffmanTable,
    symbols: &[u8],
    bytes: &mut Vec<u8>,
) -> Result<(), Error> {
    bytes.clear();
    let bound = (symbols.len() * usize::from(table.max_bits)).div_ceil(8) + 8;
    bytes.resize(bound, 0);
    let mut pos = 0usize;
    let result = encode_into(table, symbols, &mut bytes[..bound], &mut pos);
    bytes.truncate(pos);
    result
}

/// Encodes `symbols` into a 4-stream Huffman-coded block (jump table + 4 streams).
///
/// # Errors
/// Returns `InvalidHuffmanCode` if a symbol is not present in the table, the
/// stream is too small for 4 streams, or a stream length overflows u16.
pub(crate) fn encode_stream_4(
    table: &HuffmanTable,
    symbols: &[u8],
    scratch: &mut EntropyScratch,
) -> Result<(), Error> {
    if symbols.len() < 12 {
        return Err(Error::InvalidHuffmanCode);
    }
    let segment_size = symbols.len().div_ceil(4);
    // One contiguous buffer: header placeholder (3 u16 lengths) + stream data.
    let bound = (symbols.len() * usize::from(table.max_bits)).div_ceil(8) + 8;
    let buf = &mut scratch.huf_stream_buf;
    buf.clear();
    buf.resize(3 * 2 + bound, 0);
    let data_start = 3 * 2;
    let mut pos = 0usize;
    let mut lengths = [0u16; 3];
    let mut offset = 0usize;
    for length in &mut lengths {
        let len = segment_size.min(symbols.len() - offset);
        let before = pos;
        encode_into(
            table,
            &symbols[offset..offset + len],
            &mut buf[data_start..],
            &mut pos,
        )?;
        *length = u16::try_from(pos - before).map_err(|_| Error::InvalidHuffmanCode)?;
        offset += len;
    }
    encode_into(table, &symbols[offset..], &mut buf[data_start..], &mut pos)?;

    buf.truncate(data_start + pos);

    for (i, length) in lengths.iter().enumerate() {
        buf[i * 2..i * 2 + 2].copy_from_slice(&length.to_le_bytes());
    }
    Ok(())
}
