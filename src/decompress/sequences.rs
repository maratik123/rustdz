//! Sequences section decoding.

use crate::Error;
use crate::decompress::fse::FseDecoder;

struct BitReader<'a> {
    src: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn peek(&self, n: u32) -> Result<u32, Error> {
        if self.pos + n as usize > self.src.len() * 8 {
            return Err(Error::InvalidHuffmanTable);
        }
        let mut v = 0u32;
        for i in 0..n {
            let bit = (self.src[(self.pos + i as usize) / 8] >> ((self.pos + i as usize) % 8)) & 1;
            v |= u32::from(bit) << i;
        }
        Ok(v)
    }

    const fn skip(&mut self, n: u32) -> Result<(), Error> {
        if self.pos + n as usize > self.src.len() * 8 {
            return Err(Error::InvalidHuffmanTable);
        }
        self.pos += n as usize;
        Ok(())
    }
}

/// Parses an FSE table description (RFC 8878 §4.1.1).
///
/// Returns `(table_log, max_symbol_value, normalized_counter, consumed_bytes)`.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the description is truncated or corrupt.
pub fn parse_fse_table_description(src: &[u8]) -> Result<(u8, u8, Vec<i16>, usize), Error> {
    let mut reader = BitReader { src, pos: 0 };
    let accuracy_log = reader.peek(4)? + 5;
    if accuracy_log > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    reader.skip(4)?;
    let mut remaining = (1i64 << accuracy_log) + 1;
    let mut threshold = 1i64 << accuracy_log;
    let mut nb_bits = i64::from(accuracy_log) + 1;
    let mut counters = Vec::new();
    let mut previous0 = false;
    loop {
        if previous0 {
            loop {
                let code = reader.peek(2)?;
                reader.skip(2)?;
                if code == 3 {
                    counters.extend([0; 3]);
                    continue;
                }
                counters.extend(std::iter::repeat_n(0, code as usize));
                break;
            }
            if counters.len() >= 256 {
                return Err(Error::InvalidHuffmanTable);
            }
        }
        let max = (2 * threshold - 1) - remaining;
        let low =
            reader.peek(u32::try_from(nb_bits - 1).map_err(|_| Error::InvalidHuffmanTable)?)?;
        let mut count;
        if i64::from(low) < max {
            count = i64::from(low);
            reader.skip(u32::try_from(nb_bits - 1).map_err(|_| Error::InvalidHuffmanTable)?)?;
        } else {
            let full =
                reader.peek(u32::try_from(nb_bits).map_err(|_| Error::InvalidHuffmanTable)?)?;
            reader.skip(u32::try_from(nb_bits).map_err(|_| Error::InvalidHuffmanTable)?)?;
            count = i64::from(full);
            if count >= threshold {
                count -= max;
            }
        }
        count -= 1;
        if count >= 0 {
            remaining -= count;
        } else {
            remaining += count;
        }
        counters.push(i16::try_from(count).map_err(|_| Error::InvalidHuffmanTable)?);
        previous0 = count == 0;
        if remaining < threshold {
            if remaining <= 1 {
                break;
            }
            nb_bits = i64::from(remaining.ilog2()) + 1;
            threshold = 1i64 << (nb_bits - 1);
        }
        if counters.len() >= 256 {
            break;
        }
    }
    if remaining != 1 {
        return Err(Error::InvalidHuffmanTable);
    }
    if counters.len() < 2 {
        return Err(Error::InvalidHuffmanTable);
    }
    let consumed = reader.pos.div_ceil(8);
    let max_symbol_value =
        u8::try_from(counters.len() - 1).map_err(|_| Error::InvalidHuffmanTable)?;
    Ok((
        u8::try_from(accuracy_log).map_err(|_| Error::InvalidHuffmanTable)?,
        max_symbol_value,
        counters,
        consumed,
    ))
}

/// Decodes a sequences section body (after `parse_sequences_header`).
///
/// Only the `FSE_Compressed` mode (2) for all three symbol types is supported;
/// anything else returns `Unsupported`.
///
/// # Errors
/// Returns `Unsupported` for unsupported modes, `InvalidHuffmanTable` for a
/// corrupt table description, or `UnexpectedEof`/`InvalidHuffmanCode` from the
/// FSE decoder.
pub fn decode_sequences(src: &[u8], number: u32, modes: u8) -> Result<Vec<u8>, Error> {
    let literals = (modes >> 6) & 0x3;
    let offsets = (modes >> 4) & 0x3;
    let match_ = (modes >> 2) & 0x3;
    if literals != 2 || offsets != 2 || match_ != 2 {
        return Err(Error::Unsupported);
    }
    let (table_log, max_symbol_value, normalized_counter, consumed) =
        parse_fse_table_description(src)?;
    let decoder = FseDecoder::new(table_log, max_symbol_value, &normalized_counter)?;
    decoder.decode_stream(
        &src[consumed..],
        usize::try_from(number).map_err(|_| Error::InvalidHuffmanTable)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    /// Encodes an FSE table description (RFC 8878 §4.1.1) for tests.
    fn encode_table_description(table_log: u8, counters: &[i16]) -> Vec<u8> {
        let table_size = 1i64 << table_log;
        let mut bits: Vec<u32> = Vec::new();
        let mut push = |v: u32, n: u32| {
            for i in 0..n {
                bits.push((v >> i) & 1);
            }
        };
        push(u32::from(table_log - 5), 4);
        let mut remaining = table_size + 1;
        let mut threshold = table_size;
        let mut nb_bits = i64::from(table_log) + 1;
        let mut symbol = 0usize;
        let mut previous_is_0 = false;
        while symbol < counters.len() && remaining > 1 {
            if previous_is_0 {
                let start = symbol;
                while symbol < counters.len() && counters[symbol] == 0 {
                    symbol += 1;
                }
                if symbol == counters.len() {
                    break;
                }
                let mut zeros = symbol - start;
                while zeros >= 3 {
                    push(3, 2);
                    zeros -= 3;
                }
                push(u32::try_from(zeros).unwrap(), 2);
            }
            let count = i64::from(counters[symbol]);
            symbol += 1;
            let max = (2 * threshold - 1) - remaining;
            remaining -= count.abs();
            let mut c = count + 1;
            if c >= threshold {
                c += max;
            }
            let bits_used = nb_bits - i64::from(c < max);
            push(u32::try_from(c).unwrap(), u32::try_from(bits_used).unwrap());
            previous_is_0 = c == 1;
            while remaining < threshold {
                nb_bits -= 1;
                threshold >>= 1;
            }
        }
        let mut out = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            if b == 1 {
                out[i / 8] |= 1 << (i % 8);
            }
        }
        out
    }

    /// Encodes symbols with the decoder (test helper, mirrors fse.rs tests).
    fn encode_fse(decoder: &FseDecoder, symbols: &[u8]) -> Vec<u8> {
        fn search(table: &[(u8, u8, u16)], symbols: &[u8], states: &mut [usize], i: usize) -> bool {
            if i == symbols.len() {
                return true;
            }
            let candidates: Vec<usize> = table
                .iter()
                .enumerate()
                .filter(|(_, c)| c.0 == symbols[i])
                .map(|(st, _)| st)
                .collect();
            for st in candidates {
                if i == 0 {
                    states[i] = st;
                    if search(table, symbols, states, i + 1) {
                        return true;
                    }
                } else {
                    let cell = &table[states[i - 1]];
                    let range = 1usize << cell.1;
                    if st >= cell.2 as usize && st < cell.2 as usize + range {
                        states[i] = st;
                        if search(table, symbols, states, i + 1) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        let table: Vec<(u8, u8, u16)> = decoder
            .table
            .iter()
            .map(|c| (c.symbol, c.nb_bits, c.new_state))
            .collect();
        let table_log = decoder.table_log;
        let mut states = vec![0usize; symbols.len()];
        assert!(
            search(&table, symbols, &mut states, 0),
            "no valid state chain"
        );
        let mut low_bits = vec![0u32; symbols.len()];
        for i in 0..symbols.len().saturating_sub(1) {
            let cell = &table[states[i]];
            let diff = i32::try_from(states[i + 1]).unwrap() - i32::from(cell.2);
            low_bits[i] = u32::try_from(diff).unwrap();
        }
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        for i in (0..symbols.len()).rev() {
            container |= u64::from(low_bits[i]) << bit_pos;
            bit_pos += u32::from(table[states[i]].1);
        }
        container |= u64::from(u32::try_from(states[0]).unwrap()) << bit_pos;
        bit_pos += u32::from(table_log);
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
    fn parses_simple_table_description() {
        let src = encode_table_description(5, &[1, 1, 30]);
        let (table_log, max_symbol_value, counters, consumed) =
            parse_fse_table_description(&src).unwrap();
        assert_eq!(table_log, 5);
        assert_eq!(max_symbol_value, 2);
        assert_eq!(counters, vec![1, 1, 30]);
        assert_eq!(consumed, src.len());
    }

    #[test]
    fn parses_table_with_zero_repeats() {
        // symbol 0: 1, symbol 1: 0, symbol 2: 0, symbol 3: 31 -> sum 32
        let src = encode_table_description(5, &[1, 0, 0, 31]);
        let (table_log, max_symbol_value, counters, _) = parse_fse_table_description(&src).unwrap();
        assert_eq!(table_log, 5);
        assert_eq!(max_symbol_value, 3);
        assert_eq!(counters, vec![1, 0, 0, 31]);
    }

    #[test]
    fn rejects_truncated_description() {
        let src = encode_table_description(5, &[1, 1, 30]);
        assert_matches!(
            parse_fse_table_description(&src[..2]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn rejects_table_log_too_large() {
        // accuracy_log 13 -> 5 + 8 = 13 > 12
        let src = vec![8]; // low 4 bits = 8
        assert_matches!(
            parse_fse_table_description(&src),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn rejects_sum_mismatch() {
        // counters sum to 33, but table size is 32 -> corrupt
        let src = encode_table_description(5, &[1, 1, 31]);
        assert_matches!(
            parse_fse_table_description(&src),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn decode_sequences_round_trip() {
        let table_log = 5u8;
        let counters = vec![1, 1, 30];
        let desc = encode_table_description(table_log, &counters);
        let decoder = FseDecoder::new(table_log, 2, &counters).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let stream = encode_fse(&decoder, &symbols);
        let mut src = desc;
        src.extend_from_slice(&stream);
        let out = decode_sequences(&src, u32::try_from(symbols.len()).unwrap(), 0xA8).unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn decode_sequences_rejects_unsupported_modes() {
        let src = encode_table_description(5, &[1, 1, 30]);
        // literals=0 (Predefined) -> unsupported
        assert_matches!(decode_sequences(&src, 3, 0x00), Err(Error::Unsupported));
        // match=1 (RLE) -> unsupported
        assert_matches!(
            decode_sequences(&src, 3, (2u8 << 6) | (2u8 << 4) | (1u8 << 2)),
            Err(Error::Unsupported)
        );
    }
}
