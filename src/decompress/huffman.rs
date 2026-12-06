//! Huffman decoding.

use crate::Error;

/// Bit reader abstraction for Huffman-coded streams.
pub trait BitReader {
    /// Peeks `n` bits without consuming them; the first bit read is the most significant bit of the returned value.
    /// Returns `None` if the stream ends before `n` bits can be read.
    fn peek_bits(&self, n: u8) -> Option<u32>;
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
        fn peek_bits(&self, n: u8) -> Option<u32> {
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
}
