//! Stream decoding glue for Huffman-coded literals blocks.

use super::bit_reader::StreamBitReader;
use super::decoder::{DecodeEntry, HuffmanDecoder};
use crate::error::Error;

/// Decodes the common prefix (length `min(seg lens)`) of the 4 streams, interleaved:
/// one 4-symbol chunk per stream per loop iteration (16 symbols per iteration).
///
/// Returns `InvalidHuffmanCode` if any code is invalid or a stream ends early.
pub(crate) fn decode_common_prefix(
    decoder: &HuffmanDecoder,
    readers: &mut [StreamBitReader<'_>; 4],
    out_ranges: &mut [&mut [u8]; 4],
) -> Result<(), Error> {
    let n = out_ranges
        .iter()
        .map(|s| s.len())
        .fold(usize::MAX, usize::min);
    let max_bits = u32::from(decoder.max_bits);
    let table = &decoder.table;
    let mask = decoder.mask;
    let chunks = n / 4;
    for chunk_idx in 0..chunks {
        let mut container = [0u64; 4];
        let mut consumed = [0u32; 4];
        for j in 0..4 {
            let reader = &mut readers[j];
            container[j] = reader.container;
            consumed[j] = reader.bits_consumed;
            reader.container = container[j];
            reader.bits_consumed = consumed[j];
            if consumed[j] + max_bits * 4 > 64 {
                let _ = reader.is_unfinished();
                container[j] = reader.container;
                consumed[j] = reader.bits_consumed;
            }
        }
        let mut entries = [DecodeEntry { sym: 0, nb_bits: 0 }; 16];
        for k in 0..4 {
            for j in 0..4 {
                let bits = if consumed[j] > 64 {
                    0
                } else {
                    let v = (container[j] << (consumed[j] & 63)) >> ((64 - max_bits) & 63);
                    u32::try_from(v).unwrap_or(0) & ((1u32 << max_bits) - 1)
                };
                let e = table[(bits as usize) & mask & 0x7FF];
                entries[j * 4 + k] = e;
                consumed[j] += u32::from(e.nb_bits);
            }
        }
        if entries.iter().any(|e| e.nb_bits == 0) {
            return Err(Error::InvalidHuffmanCode);
        }
        for j in 0..4 {
            let dst = &mut out_ranges[j][chunk_idx * 4..chunk_idx * 4 + 4];
            dst[0] = entries[j * 4].sym;
            dst[1] = entries[j * 4 + 1].sym;
            dst[2] = entries[j * 4 + 2].sym;
            dst[3] = entries[j * 4 + 3].sym;
        }
        for j in 0..4 {
            let reader = &mut readers[j];
            reader.container = container[j];
            reader.bits_consumed = consumed[j];
        }
    }
    // Common remainder (0..3 symbols per stream) with a single sequential pass.
    let offset = chunks * 4;
    for j in 0..4 {
        let slice = &mut out_ranges[j];
        for idx in offset..n {
            let reader = &mut readers[j];
            if reader.bits_consumed + max_bits > 64 {
                let _ = reader.is_unfinished();
            }
            *slice.get_mut(idx).ok_or(Error::InvalidHuffmanCode)? = decoder.decode(reader)?;
        }
    }
    Ok(())
}

/// Decodes the tail of the first three streams (`seg_len - common` symbols,
/// 0..=3) sequentially through the standard single-symbol decode path.
pub(crate) fn decode_tail(
    decoder: &HuffmanDecoder,
    reader: &mut StreamBitReader<'_>,
    dst: &mut [u8],
) -> Result<(), Error> {
    let max_bits = u32::from(decoder.max_bits);
    for byte in dst {
        if reader.bits_consumed + max_bits > 64 {
            let _ = reader.is_unfinished();
        }
        *byte = decoder.decode(reader)?;
    }
    Ok(())
}

/// Decodes `seg_len` symbols from `reader`, requiring the stream to be fully consumed.
fn decode_segment(
    decoder: &HuffmanDecoder,
    reader: &mut StreamBitReader<'_>,
    seg_len: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let start = out.len();
    out.resize(start + seg_len, 0);
    let dst = &mut out[start..start + seg_len];
    let max_bits = u32::from(decoder.max_bits);
    let table = &decoder.table;
    let mask = decoder.mask;
    let (chunks, remainder) = dst.as_chunks_mut::<4>();
    let mut container = reader.container;
    let mut consumed = reader.bits_consumed;
    for chunk in chunks {
        reader.container = container;
        reader.bits_consumed = consumed;
        if consumed + max_bits * 4 > 64 {
            let _ = reader.is_unfinished();
            container = reader.container;
            consumed = reader.bits_consumed;
        }
        let mut entries = [DecodeEntry { sym: 0, nb_bits: 0 }; 4];
        for entry in &mut entries {
            let bits = if consumed > 64 {
                0
            } else {
                let v = (container << (consumed & 63)) >> ((64 - max_bits) & 63);
                u32::try_from(v).unwrap_or(0) & ((1u32 << max_bits) - 1)
            };
            let e = table[(bits as usize) & mask & 0x7FF];
            *entry = e;
            consumed += u32::from(e.nb_bits);
        }
        if entries.iter().any(|e| e.nb_bits == 0) {
            out.truncate(start);
            return Err(Error::InvalidHuffmanCode);
        }
        chunk[0] = entries[0].sym;
        chunk[1] = entries[1].sym;
        chunk[2] = entries[2].sym;
        chunk[3] = entries[3].sym;
    }
    reader.container = container;
    reader.bits_consumed = consumed;
    for byte in remainder {
        if reader.bits_consumed + max_bits > 64 {
            let _ = reader.is_unfinished();
        }
        *byte = decoder.decode(reader)?;
    }
    let _ = reader.is_unfinished();
    if !reader.is_end_of_stream() {
        return Err(Error::InvalidHuffmanCode);
    }
    Ok(())
}

/// Decodes a 1-stream Huffman-coded literals block.
///
/// # Errors
/// Returns `UnexpectedEof` if the stream ends mid-code, `InvalidHuffmanCode` if a
/// code is not in the table, or if the stream is not fully consumed.
pub fn decode_stream(
    decoder: &HuffmanDecoder,
    src: &[u8],
    dst_size: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let mut reader = StreamBitReader::new(src)?;
    out.clear();
    out.try_reserve_exact(dst_size)
        .map_err(Error::OutOfMemory)?;
    decode_segment(decoder, &mut reader, dst_size, out)?;
    Ok(())
}
