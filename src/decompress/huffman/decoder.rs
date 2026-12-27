//! Huffman decode tables and 4-stream decoding.

use super::bit_reader::{BitReader, StreamBitReader};
use super::stream::{decode_common_prefix, decode_tail};
use crate::error::Error;

/// Flat 2-byte decode entry: `nb_bits == 0` marks an invalid (empty) code.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct DecodeEntry {
    pub(crate) sym: u8,
    pub(crate) nb_bits: u8,
}

/// Canonical Huffman decoder built from per-symbol weights.
#[derive(Debug)]
pub struct HuffmanDecoder {
    /// 2-byte entries, max table log 11 -> 2048 entries (4096 bytes).
    pub(crate) table: [DecodeEntry; 2048],
    pub(crate) max_bits: u8,
    pub(crate) mask: usize,
}

impl HuffmanDecoder {
    /// Builds a decoder from per-symbol weights (0 = absent).
    ///
    /// # Errors
    /// Returns an error if the weights are invalid (too many symbols, weight out of range,
    /// fewer than two weight-1 symbols, or an odd number of weight-1 symbols).
    pub fn new(weights: &[u8]) -> Result<Self, Error> {
        if weights.len() > 256 {
            return Err(Error::InvalidHuffmanTable);
        }
        // Explicit weight bound: weights are 1..=15 (HUF_TABLELOG_MAX+1 range,
        // the weight cannot exceed the max table log of 11 anyway).
        let mut sum = 0u32;
        let mut rank_one = 0u32;
        for &w in weights {
            if w > 15 {
                // Explicit weight bound: non-zero weights must be <= 15.
                return Err(Error::InvalidHuffmanTable);
            }
            if w > 0 {
                sum += 1u32 << (w - 1);
                if w == 1 {
                    rank_one += 1;
                }
            }
        }
        if sum == 0 {
            return Err(Error::InvalidHuffmanTable);
        }
        if rank_one < 2 || rank_one & 1 != 0 {
            return Err(Error::InvalidHuffmanTable);
        }
        let max_bits_u32 = if sum.is_power_of_two() {
            sum.trailing_zeros()
        } else {
            sum.ilog2() + 1
        };
        if max_bits_u32 > 11 {
            return Err(Error::InvalidHuffmanTable);
        }
        let max_bits = u8::try_from(max_bits_u32).map_err(|_| Error::InvalidHuffmanTable)?;
        for &w in weights {
            if w > 0 && u32::from(w) > u32::from(max_bits) {
                return Err(Error::InvalidHuffmanTable);
            }
        }
        let mut order: Vec<usize> = (0..weights.len()).filter(|&i| weights[i] > 0).collect();
        order.sort_by_key(|&i| weights[i]);
        let mut table = [DecodeEntry { sym: 0, nb_bits: 0 }; 2048];
        let mask = (1usize << max_bits) - 1;
        let mut u_start = 0usize;
        for &i in &order {
            let w = weights[i];
            let nb_bits = max_bits + 1 - w;
            let length = 1usize << (w - 1);
            let symbol = u8::try_from(i).map_err(|_| Error::InvalidHuffmanTable)?;
            for item in &mut table[u_start..u_start + length] {
                *item = DecodeEntry {
                    sym: symbol,
                    nb_bits,
                };
            }
            u_start += length;
        }
        Ok(Self {
            table,
            max_bits,
            mask,
        })
    }

    /// Decodes a single symbol.
    ///
    /// # Errors
    /// Returns an error if the stream ends mid-code or the code is not in the table.
    pub fn decode(&self, reader: &mut impl BitReader) -> Result<u8, Error> {
        let bits = reader
            .peek_bits(self.max_bits)
            .ok_or(Error::UnexpectedEof)?;
        let entry = self.table[(bits as usize) & self.mask & 0x7FF];
        if entry.nb_bits == 0 {
            return Err(Error::InvalidHuffmanCode);
        }
        reader
            .skip_bits(entry.nb_bits)
            .ok_or(Error::UnexpectedEof)?;
        Ok(entry.sym)
    }
}

/// Decodes a 4-stream Huffman-coded literals block (RFC 8878 §4.2.2, §3.1.1.3.1.6).
///
/// The input is a jump table (3 little-endian u16 lengths) followed by 4
/// Huffman-coded streams, one per output segment of size `(dst_size+3)/4`.
///
/// # Errors
/// Returns `InvalidHuffmanCode` if the jump table is inconsistent, the stream
/// is too small, or a stream is not fully consumed; `UnexpectedEof` if a stream
/// ends mid-code.
pub fn decode_stream_4(
    decoder: &HuffmanDecoder,
    src: &[u8],
    dst_size: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    if dst_size < 6 {
        return Err(Error::InvalidHuffmanCode);
    }
    if src.len() < 10 {
        return Err(Error::InvalidHuffmanCode);
    }
    let Some(head) = src.first_chunk::<6>() else {
        return Err(Error::UnexpectedEof);
    };
    let (chunks, _rem) = head.as_chunks::<2>();
    let length1 = u16::from_le_bytes(chunks[0]) as usize;
    let length2 = u16::from_le_bytes(chunks[1]) as usize;
    let length3 = u16::from_le_bytes(chunks[2]) as usize;
    let length4 = src
        .len()
        .checked_sub(length1 + length2 + length3 + 6)
        .ok_or(Error::InvalidHuffmanCode)?;
    let istart1 = 6;
    let istart2 = istart1 + length1;
    let istart3 = istart2 + length2;
    let istart4 = istart3 + length3;
    if istart4 + length4 != src.len() {
        return Err(Error::InvalidHuffmanCode);
    }
    for (start, len) in [
        (istart1, length1),
        (istart2, length2),
        (istart3, length3),
        (istart4, length4),
    ] {
        let end = start.checked_add(len).ok_or(Error::InvalidHuffmanCode)?;
        if end > src.len() {
            return Err(Error::InvalidHuffmanCode);
        }
    }
    let segment_size = dst_size.div_ceil(4);
    out.clear();
    out.try_reserve_exact(dst_size)
        .map_err(Error::OutOfMemory)?;
    out.resize(dst_size, 0u8);
    let s = &mut out[..];
    let (dst0, r) = s.split_at_mut(segment_size);
    let (dst1, r) = r.split_at_mut(segment_size);
    let (dst2, r) = r.split_at_mut(segment_size);
    let dst3 = r;
    let mut readers = [
        StreamBitReader::new(&src[istart1..istart1 + length1])?,
        StreamBitReader::new(&src[istart2..istart2 + length2])?,
        StreamBitReader::new(&src[istart3..istart3 + length3])?,
        StreamBitReader::new(&src[istart4..istart4 + length4])?,
    ];
    let mut out_ranges: [&mut [u8]; 4] = [dst0, dst1, dst2, dst3];
    let start = 0usize;
    let common_n = out_ranges[3].len();
    if let Err(err) = decode_common_prefix(decoder, &mut readers, &mut out_ranges) {
        out.truncate(start);
        return Err(err);
    }
    for i in 0..3 {
        if let Err(err) = decode_tail(decoder, &mut readers[i], &mut out_ranges[i][common_n..]) {
            out.truncate(start);
            return Err(err);
        }
    }
    // Final stream-end validation for all 4 readers, mirroring the original contract.
    for reader in &mut readers {
        let _ = reader.is_unfinished();
        if !reader.is_end_of_stream() {
            out.clear();
            return Err(Error::InvalidHuffmanCode);
        }
    }
    if out.len() != dst_size {
        return Err(Error::InvalidHuffmanCode);
    }
    Ok(())
}
