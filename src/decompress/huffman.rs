//! Huffman decoding.

use crate::error::Error;

/// Bit reader abstraction for Huffman-coded streams.
pub trait BitReader {
    /// Reads `n` bits, consuming them; the first bit read is the most significant bit of the returned value.
    /// Returns `None` if the stream ends before `n` bits can be read.
    fn read_bits(&mut self, n: u8) -> Option<u32>;

    /// Peeks `n` bits without consuming them.
    fn peek_bits(&mut self, n: u8) -> Option<u32>;

    /// Skips `n` bits without returning them.
    fn skip_bits(&mut self, n: u8) -> Option<()>;
}

/// Flat 2-byte decode entry: `nb_bits == 0` marks an invalid (empty) code.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct DecodeEntry {
    sym: u8,
    nb_bits: u8,
}

/// Canonical Huffman decoder built from per-symbol weights.
#[derive(Debug)]
pub struct HuffmanDecoder {
    /// 2-byte entries, max table log 11 -> 2048 entries (4096 bytes).
    table: [DecodeEntry; 2048],
    max_bits: u8,
    mask: usize,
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

/// Concrete bit reader over a Huffman-coded literals-block bitstream (RFC 8878 §4.2.2).
///
/// Mirrors the C reference's `BIT_DStream_t` semantics: reverse-order storage,
/// last byte holds the endMark as its highest set bit.
#[derive(Debug)]
pub struct StreamBitReader<'a> {
    src: &'a [u8],
    start: usize,
    limit_ptr: usize,
    ptr: usize,
    bits_consumed: u32,
    container: u64,
}

impl<'a> StreamBitReader<'a> {
    /// Creates a reader over `src`.
    ///
    /// # Errors
    /// Returns `UnexpectedEof` if `src` is empty, or `InvalidHuffmanCode` if the
    /// last byte is zero (endMark missing).
    pub fn new(src: &'a [u8]) -> Result<Self, Error> {
        if src.is_empty() {
            return Err(Error::UnexpectedEof);
        }
        let last_byte = src[src.len() - 1];
        if last_byte == 0 {
            return Err(Error::InvalidHuffmanCode);
        }
        let highbit = last_byte.ilog2();
        let mut bits_consumed = 8 - highbit;
        let (ptr, container) = if src.len() >= 8 {
            let ptr = src.len() - 8;
            let Some(arr8) = src.get(ptr..).and_then(|s| s.first_chunk::<8>()) else {
                return Err(Error::UnexpectedEof);
            };
            let container = u64::from_le_bytes(*arr8);
            (ptr, container)
        } else {
            let mut container = 0u64;
            for (i, &b) in src.iter().enumerate() {
                container |= u64::from(b) << (8 * i);
            }
            bits_consumed +=
                u32::try_from((8 - src.len()) * 8).map_err(|_| Error::UnexpectedEof)?;
            (0, container)
        };
        Ok(Self {
            src,
            start: 0,
            limit_ptr: 8,
            ptr,
            bits_consumed,
            container,
        })
    }

    /// Returns true if the stream has been consumed exactly to its end.
    ///
    /// The reference implementation provides no explicit end-of-stream marker.
    /// This is a heuristic: the stream is considered finished when the bit
    /// reader has consumed exactly 64 bits and the pointer is back at the start.
    /// It is not a proof that the stream is well-formed; callers must still
    /// validate the decoded output length and the stream's total size.
    ///
    /// Returns true if the stream has been consumed exactly to its end.
    #[must_use]
    pub const fn is_end_of_stream(&self) -> bool {
        self.ptr == self.start && self.bits_consumed == 64
    }

    /// Returns the unconsumed head bytes of the stream (the bytes not yet read).
    ///
    /// The stream is stored in reverse order, so consumed bytes are the tail
    /// `src[ptr..]`; the head `src[..ptr]` is untouched.
    #[must_use]
    pub fn remaining(&self) -> &'a [u8] {
        &self.src[..self.ptr]
    }

    /// Returns true if the stream is not yet finished (unfinished status).
    ///
    /// Mirrors `BIT_reloadDStream() == BIT_DStream_unfinished`.
    pub(crate) fn is_unfinished(&mut self) -> bool {
        matches!(self.reload(), Ok(StreamStatus::Unfinished))
    }

    /// Returns true if the stream has overflowed (more bits requested than present).
    pub(crate) fn is_overflow(&mut self) -> bool {
        matches!(self.reload(), Ok(StreamStatus::Overflow))
    }

    /// Reads `n` bits without reloading or overflow checking, mirroring `BIT_readBits`.
    ///
    /// Returns 0 if the stream is overflowed (stale container).
    pub(crate) fn read_bits_unchecked(&mut self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        let reg_mask = 63u32;
        let v =
            (self.container << (self.bits_consumed & reg_mask)) >> ((64 - u32::from(n)) & reg_mask);
        let bits = u32::try_from(v).unwrap_or(0) & ((1u32 << n) - 1);
        self.bits_consumed += u32::from(n);
        bits
    }

    /// Loads the next container from `src` starting at `ptr` (mirrors the
    /// shared `BIT_reloadDStream` tail-byte load).
    fn load_container(&mut self) -> Result<(), Error> {
        let Some(arr8) = self.src.get(self.ptr..).and_then(|s| s.first_chunk::<8>()) else {
            return Err(Error::UnexpectedEof);
        };
        self.container = u64::from_le_bytes(*arr8);
        Ok(())
    }

    fn reload(&mut self) -> Result<StreamStatus, Error> {
        if self.bits_consumed > 64 {
            return Ok(StreamStatus::Overflow);
        }
        if self.ptr >= self.limit_ptr {
            self.ptr -= (self.bits_consumed >> 3) as usize;
            self.bits_consumed &= 7;
            self.load_container()?;
            return Ok(StreamStatus::Unfinished);
        }
        if self.ptr == self.start {
            if self.bits_consumed < 64 {
                return Ok(StreamStatus::EndOfBuffer);
            }
            return Ok(StreamStatus::Completed);
        }
        let nb_bytes = (self.bits_consumed >> 3) as usize;
        let available = self.ptr - self.start;
        let (result, nb_bytes) = if nb_bytes > available {
            (StreamStatus::EndOfBuffer, available)
        } else {
            (StreamStatus::Unfinished, nb_bytes)
        };
        self.ptr -= nb_bytes;
        self.bits_consumed -= u32::try_from(nb_bytes * 8).map_err(|_| Error::UnexpectedEof)?;
        self.load_container()?;
        Ok(result)
    }
}

enum StreamStatus {
    Unfinished,
    EndOfBuffer,
    Completed,
    Overflow,
}

impl BitReader for StreamBitReader<'_> {
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        Some(self.read_bits_unchecked(n))
    }

    fn peek_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if self.bits_consumed > 64 {
            return Some(0);
        }
        let reg_mask = 63u32;
        let v =
            (self.container << (self.bits_consumed & reg_mask)) >> ((64 - u32::from(n)) & reg_mask);
        let bits = u32::try_from(v).ok()? & ((1u32 << n) - 1);
        Some(bits)
    }

    fn skip_bits(&mut self, n: u8) -> Option<()> {
        if n == 0 {
            return Some(());
        }
        self.bits_consumed += u32::from(n);
        Some(())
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

/// Decodes the common prefix (length `min(seg lens)`) of the 4 streams, interleaved:
/// one 4-symbol chunk per stream per loop iteration (16 symbols per iteration).
///
/// Returns `InvalidHuffmanCode` if any code is invalid or a stream ends early.
fn decode_common_prefix(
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
fn decode_tail(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{encode_4stream, encode_stream};
    use std::assert_matches;

    struct MockReader {
        bits: Vec<bool>,
        pos: usize,
    }

    impl MockReader {
        fn new(bits: &[bool]) -> Self {
            Self {
                bits: bits.to_vec(),
                pos: 0,
            }
        }
    }

    impl BitReader for MockReader {
        fn read_bits(&mut self, n: u8) -> Option<u32> {
            if self.pos + usize::from(n) > self.bits.len() {
                return None;
            }
            let mut v = 0u32;
            for i in 0..n {
                v = (v << 1) | u32::from(self.bits[self.pos + usize::from(i)]);
            }
            self.pos += usize::from(n);
            Some(v)
        }

        fn peek_bits(&mut self, n: u8) -> Option<u32> {
            if self.pos + usize::from(n) > self.bits.len() {
                return None;
            }
            let mut v = 0u32;
            for i in 0..n {
                v = (v << 1) | u32::from(self.bits[self.pos + usize::from(i)]);
            }
            Some(v)
        }

        fn skip_bits(&mut self, n: u8) -> Option<()> {
            if self.pos + usize::from(n) > self.bits.len() {
                return None;
            }
            self.pos += usize::from(n);
            Some(())
        }
    }

    fn bits(s: &str) -> Vec<bool> {
        s.chars().map(|c| c == '1').collect()
    }

    #[test]
    fn known_table_decodes_symbols() {
        // RFC 8878 §4.2.1 example: weights [4,3,2,0,1,1], depth 4.
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        // Codes: 0 -> 1, 1 -> 01, 2 -> 001, 4 -> 0000, 5 -> 0001.
        let mut reader = MockReader::new(&bits("10000"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
        let mut reader = MockReader::new(&bits("01000"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
        let mut reader = MockReader::new(&bits("00000"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 4);
        let mut reader = MockReader::new(&bits("00010"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 5);
    }

    #[test]
    fn decodes_sequence_consuming_correct_bits() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        // "0145" encoded as 1 01 0000 0001
        let mut reader = MockReader::new(&bits("10100000001"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
        assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
        assert_eq!(decoder.decode(&mut reader).unwrap(), 4);
        assert_eq!(decoder.decode(&mut reader).unwrap(), 5);
        assert_eq!(reader.pos, 11);
    }

    #[test]
    fn read_bits_consumes_and_matches_peek_skip() {
        let mut reader = MockReader::new(&bits("10110"));
        let v = reader.read_bits(3).unwrap();
        assert_eq!(v, 0b101);
        assert_eq!(reader.pos, 3);
        let mut reader = MockReader::new(&bits("10110"));
        let peeked = reader.peek_bits(3).unwrap();
        reader.skip_bits(3).unwrap();
        assert_eq!(peeked, 0b101);
        assert_eq!(reader.pos, 3);
    }

    #[test]
    fn empty_table_rejected() {
        assert_matches!(HuffmanDecoder::new(&[]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn single_symbol_rejected() {
        assert_matches!(HuffmanDecoder::new(&[1]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn weight_out_of_range_rejected() {
        assert_matches!(HuffmanDecoder::new(&[16]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn table_with_no_weight_one_symbols_rejected() {
        assert_matches!(HuffmanDecoder::new(&[2]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn too_many_symbols_rejected() {
        let weights = vec![1u8; 257];
        assert_matches!(
            HuffmanDecoder::new(&weights),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn stream_end_mid_code_errors() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        let mut reader = MockReader::new(&bits("1"));
        assert_matches!(decoder.decode(&mut reader), Err(Error::UnexpectedEof));
    }

    #[test]
    fn invalid_code_errors() {
        // weights [1,1,3]: sum = 6, depth 3, codes 0 -> 000, 1 -> 001, 2 -> 1
        let decoder = HuffmanDecoder::new(&[1, 1, 3]).unwrap();
        let mut reader = MockReader::new(&bits("110"));
        assert_matches!(decoder.decode(&mut reader), Err(Error::InvalidHuffmanCode));
    }

    #[test]
    fn two_symbol_table() {
        let decoder = HuffmanDecoder::new(&[1, 1]).unwrap();
        let mut reader = MockReader::new(&bits("01"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
        assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
    }

    #[test]
    fn stream_reader_decodes_1_stream() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let src = encode_stream(&weights, &[0, 1, 4, 5]);
        let mut out = Vec::new();
        decode_stream(&decoder, &src, 4, &mut out).unwrap();
        assert_eq!(out, vec![0, 1, 4, 5]);
    }

    #[test]
    fn stream_reader_rejects_empty_stream() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        assert_matches!(
            decode_stream(&decoder, &[], 4, &mut Vec::new()),
            Err(Error::UnexpectedEof)
        );
    }

    #[test]
    fn stream_reader_rejects_zero_last_byte() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        let src = vec![0x01, 0x00];
        assert_matches!(
            decode_stream(&decoder, &src, 4, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn stream_reader_rejects_invalid_code() {
        // weights [1,1,3]: codes 0 -> 000, 1 -> 001, 2 -> 0
        let decoder = HuffmanDecoder::new(&[1, 1, 3]).unwrap();
        let src = vec![0x1C];
        assert_matches!(
            decode_stream(&decoder, &src, 1, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn stream_reader_rejects_truncated_stream() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let src = encode_stream(&weights, &[0, 1, 4, 5]);
        let truncated = &src[..src.len() - 1];
        assert_matches!(
            decode_stream(&decoder, truncated, 4, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    // --- 4-stream tests ---

    #[test]
    fn four_stream_decodes_with_jump_table() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let seg1 = [0u8, 1, 4, 5];
        let seg2 = [0u8, 1, 4, 5];
        let seg3 = [0u8, 1, 4, 5];
        let seg4 = [0u8];
        let src = encode_4stream(&weights, &[&seg1, &seg2, &seg3, &seg4]);
        let mut out = Vec::new();
        decode_stream_4(&decoder, &src, 13, &mut out).unwrap();
        assert_eq!(out, vec![0, 1, 4, 5, 0, 1, 4, 5, 0, 1, 4, 5, 0]);
    }

    #[test]
    fn four_stream_rejects_too_small_dst() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let src = encode_4stream(&weights, &[&[0, 1], &[4, 5], &[0, 1], &[0, 1]]);
        assert_matches!(
            decode_stream_4(&decoder, &src, 5, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn four_stream_rejects_short_src() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        assert_matches!(
            decode_stream_4(&decoder, &[0u8; 9], 8, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn four_stream_rejects_overflow_length4() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        // jump table claims lengths exceeding src
        let mut src = Vec::new();
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&[0u8; 4]);
        assert_matches!(
            decode_stream_4(&decoder, &src, 8, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn remaining_returns_unconsumed_head() {
        let src = vec![
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
            0x0F, 0x80,
        ];
        let mut reader = StreamBitReader::new(&src).unwrap();
        assert_eq!(reader.remaining(), &src[..8]);
        reader.skip_bits(63).unwrap();
        assert_eq!(reader.remaining(), &src[..8]);
        let _ = reader.is_unfinished();
        reader.skip_bits(1).unwrap();
        assert_eq!(reader.remaining(), &src[..0]);
    }

    #[test]
    fn four_stream_rejects_bad_stream_end() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        // stream 1 with zero last byte -> endMark missing
        let mut src = Vec::new();
        src.extend_from_slice(&1u16.to_le_bytes());
        src.extend_from_slice(&1u16.to_le_bytes());
        src.extend_from_slice(&1u16.to_le_bytes());
        src.push(0x00);
        src.push(0x01);
        src.push(0x01);
        src.push(0x01);
        assert_matches!(
            decode_stream_4(&decoder, &src, 8, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn symbol_value_255_accepted() {
        // 256 symbols, two weight-1 symbols and the rest absent.
        let mut weights = vec![0u8; 256];
        weights[0] = 1;
        weights[255] = 1;
        assert!(HuffmanDecoder::new(&weights).is_ok());
    }

    #[test]
    fn weight_15_is_rejected() {
        assert_matches!(
            HuffmanDecoder::new(&[1, 15, 1]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn last_bit_boundary_decodes() {
        // Decode exactly at the last available bit of the stream.
        let decoder = HuffmanDecoder::new(&[1, 1]).unwrap();
        let mut reader = MockReader::new(&bits("1"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
    }

    #[test]
    fn stream_exhaustion_mid_code_rejected() {
        // Stream ends exactly after the consumed bits of a partial code.
        let decoder = HuffmanDecoder::new(&[1, 1, 2]).unwrap();
        let mut reader = MockReader::new(&bits("1"));
        assert_matches!(decoder.decode(&mut reader), Err(Error::UnexpectedEof));
    }

    #[test]
    fn all_zero_weights_rejected() {
        assert_matches!(HuffmanDecoder::new(&[0]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn single_weight_one_rejected() {
        assert_matches!(
            HuffmanDecoder::new(&[1, 2]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn odd_number_of_weight_one_symbols_rejected() {
        assert_matches!(
            HuffmanDecoder::new(&[1, 1, 2, 1]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn table_log_above_11_rejected() {
        // sum = 2048 + 1 + 1 = 2050 -> max_bits = 12 > 11.
        assert_matches!(
            HuffmanDecoder::new(&[12, 1, 1]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn zero_weight_symbols_are_skipped() {
        let decoder = HuffmanDecoder::new(&[0, 1, 1]).unwrap();
        let mut reader = MockReader::new(&bits("1"));
        assert_eq!(decoder.decode(&mut reader).unwrap(), 2);
    }

    #[test]
    fn decode_stream_rejects_trailing_bytes() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let mut src = encode_stream(&weights, &[0, 1, 4, 5]);
        src.push(0xFF);
        assert_matches!(
            decode_stream(&decoder, &src, 4, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn decode_stream_rejects_zero_dst_size() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let src = encode_stream(&weights, &[0, 1, 4, 5]);
        assert_matches!(
            decode_stream(&decoder, &src, 0, &mut Vec::new()),
            Err(Error::InvalidHuffmanCode)
        );
    }
}
