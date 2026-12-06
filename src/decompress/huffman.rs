//! Huffman decoding.

use crate::Error;

/// Bit reader abstraction for Huffman-coded streams.
pub trait BitReader {
    /// Peeks `n` bits without consuming them; the first bit read is the most significant bit of the returned value.
    /// Returns `None` if the stream ends before `n` bits can be read.
    fn peek_bits(&mut self, n: u8) -> Option<u32>;
    /// Skips `n` bits. Returns `None` if the stream ends before `n` bits can be skipped.
    fn skip_bits(&mut self, n: u8) -> Option<()>;
}

/// Canonical Huffman decoder built from per-symbol weights.
#[derive(Debug)]
pub struct HuffmanDecoder {
    table: Vec<Option<(u8, u8)>>,
    max_bits: u8,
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
        let mut sum = 0u32;
        let mut rank_one = 0u32;
        for &w in weights {
            if w > 15 {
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
        let mut table = vec![None; 1 << max_bits];
        let mut u_start = 0usize;
        for &i in &order {
            let w = weights[i];
            let nb_bits = max_bits + 1 - w;
            let length = 1usize << (w - 1);
            let symbol = u8::try_from(i).map_err(|_| Error::InvalidHuffmanTable)?;
            for item in table.iter_mut().skip(u_start).take(length) {
                *item = Some((symbol, nb_bits));
            }
            u_start += length;
        }
        Ok(Self { table, max_bits })
    }

    /// Decodes a single symbol.
    ///
    /// # Errors
    /// Returns an error if the stream ends mid-code or the code is not in the table.
    pub fn decode(&self, reader: &mut impl BitReader) -> Result<u8, Error> {
        let bits = reader
            .peek_bits(self.max_bits)
            .ok_or(Error::UnexpectedEof)?;
        let (symbol, nb_bits) = self.table[bits as usize].ok_or(Error::InvalidHuffmanCode)?;
        reader.skip_bits(nb_bits).ok_or(Error::UnexpectedEof)?;
        Ok(symbol)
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
            let container = u64::from_le_bytes(
                src[ptr..ptr + 8]
                    .try_into()
                    .map_err(|_| Error::UnexpectedEof)?,
            );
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
    #[must_use]
    pub const fn is_end_of_stream(&self) -> bool {
        self.ptr == self.start && self.bits_consumed == 64
    }

    fn reload(&mut self) -> Result<StreamStatus, Error> {
        if self.bits_consumed > 64 {
            return Ok(StreamStatus::Overflow);
        }
        if self.ptr >= self.limit_ptr {
            self.ptr -= (self.bits_consumed >> 3) as usize;
            self.bits_consumed &= 7;
            let slice = self
                .src
                .get(self.ptr..self.ptr + 8)
                .ok_or(Error::UnexpectedEof)?;
            self.container =
                u64::from_le_bytes(slice.try_into().map_err(|_| Error::UnexpectedEof)?);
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
        let slice = self
            .src
            .get(self.ptr..self.ptr + 8)
            .ok_or(Error::UnexpectedEof)?;
        self.container = u64::from_le_bytes(slice.try_into().map_err(|_| Error::UnexpectedEof)?);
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
    fn peek_bits(&mut self, n: u8) -> Option<u32> {
        if matches!(self.reload(), Ok(StreamStatus::Overflow)) {
            return None;
        }
        if self.bits_consumed + u32::from(n) > 64 {
            return None;
        }
        let shift = 64 - self.bits_consumed - u32::from(n);
        let v = u32::try_from(self.container >> shift).ok()?;
        Some(v & ((1u32 << n) - 1))
    }

    fn skip_bits(&mut self, n: u8) -> Option<()> {
        if matches!(self.reload(), Ok(StreamStatus::Overflow)) {
            return None;
        }
        if self.bits_consumed + u32::from(n) > 64 {
            return None;
        }
        self.bits_consumed += u32::from(n);
        Some(())
    }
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
) -> Result<Vec<u8>, Error> {
    let mut reader = StreamBitReader::new(src)?;
    let mut out = Vec::with_capacity(dst_size);
    for _ in 0..dst_size {
        out.push(decoder.decode(&mut reader)?);
    }
    if !reader.is_end_of_stream() {
        return Err(Error::InvalidHuffmanCode);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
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

    // --- test-only C-style encoder ---

    fn encode_stream(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
        let mut sum = 0u32;
        for &w in weights {
            if w > 0 {
                sum += 1u32 << (w - 1);
            }
        }
        let max_bits = u8::try_from(if sum.is_power_of_two() {
            sum.trailing_zeros()
        } else {
            sum.ilog2() + 1
        })
        .unwrap();
        let mut order: Vec<usize> = (0..weights.len()).filter(|&i| weights[i] > 0).collect();
        order.sort_by_key(|&i| weights[i]);
        let mut codes = vec![0u32; weights.len()];
        let mut u_start = 0usize;
        for &i in &order {
            let w = weights[i];
            let nb_bits = max_bits + 1 - w;
            let length = 1usize << (w - 1);
            codes[i] = u32::try_from(u_start).unwrap() >> (max_bits - nb_bits);
            u_start += length;
        }
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        for &sym in symbols.iter().rev() {
            let w = weights[sym as usize];
            let nb_bits = max_bits + 1 - w;
            let code = codes[sym as usize];
            container |= u64::from(code) << bit_pos;
            bit_pos += u32::from(nb_bits);
        }
        // endMark
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos / 8 {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }
        if !bit_pos.is_multiple_of(8) {
            bytes.push(u8::try_from((container >> (bit_pos / 8 * 8)) & 0xFF).unwrap());
        }
        bytes
    }

    #[test]
    fn stream_reader_decodes_1_stream() {
        let weights = [4, 3, 2, 0, 1, 1];
        let decoder = HuffmanDecoder::new(&weights).unwrap();
        let src = encode_stream(&weights, &[0, 1, 4, 5]);
        let out = decode_stream(&decoder, &src, 4).unwrap();
        assert_eq!(out, vec![0, 1, 4, 5]);
    }

    #[test]
    fn stream_reader_rejects_empty_stream() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        assert_matches!(decode_stream(&decoder, &[], 4), Err(Error::UnexpectedEof));
    }

    #[test]
    fn stream_reader_rejects_zero_last_byte() {
        let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
        let src = vec![0x01, 0x00];
        assert_matches!(
            decode_stream(&decoder, &src, 4),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn stream_reader_rejects_invalid_code() {
        // weights [1,1,3]: codes 0 -> 000, 1 -> 001, 2 -> 0
        let decoder = HuffmanDecoder::new(&[1, 1, 3]).unwrap();
        let src = vec![0x1C];
        assert_matches!(
            decode_stream(&decoder, &src, 1),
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
            decode_stream(&decoder, truncated, 4),
            Err(Error::UnexpectedEof)
        );
    }
}
