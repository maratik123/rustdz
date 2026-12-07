//! Sequences section decoding.

use crate::Error;
use crate::decompress::fse::FseDecoder;
use crate::decompress::huffman::{BitReader, StreamBitReader};
use crate::decompress::literals::{
    Sequence, literals_length_params, match_length_params, offset_value,
};

struct DescriptionBitReader<'a> {
    src: &'a [u8],
    pos: usize,
}

impl DescriptionBitReader<'_> {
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
    let mut reader = DescriptionBitReader { src, pos: 0 };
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

/// Default FSE distributions (RFC 8878 §3.1.1.3.2.2).
pub(crate) const LITERALS_DEFAULT: &[i16] = &[
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
pub(crate) const MATCH_DEFAULT: &[i16] = &[
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(crate) const OFFSET_DEFAULT: &[i16] = &[
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

/// Decodes a sequences section body (after `parse_sequences_header`).
///
/// Returns the decoded sequences and the rest of the section after the consumed
/// bitstream.
///
/// # Errors
/// Returns `Unsupported` for `Repeat_Mode`, `InvalidHuffmanTable` for a corrupt
/// table description, or `UnexpectedEof`/`InvalidHuffmanCode` from the FSE decoder.
pub fn decode_sequences(
    src: &[u8],
    number: u32,
    modes: u8,
) -> Result<(Vec<Sequence>, &[u8]), Error> {
    let literals_mode = (modes >> 6) & 0x3;
    let offsets_mode = (modes >> 4) & 0x3;
    let match_mode = (modes >> 2) & 0x3;
    if literals_mode == 3 || offsets_mode == 3 || match_mode == 3 {
        return Err(Error::Unsupported);
    }

    let mut rest = src;

    // Build the three symbol decoders (Literals, Offset, Match order).
    let (literals_decoder, offsets_decoder, match_decoder) = {
        let literals = build_decoder(literals_mode, &mut rest, LITERALS_DEFAULT, 6)?;
        let offsets = build_decoder(offsets_mode, &mut rest, OFFSET_DEFAULT, 5)?;
        let match_ = build_decoder(match_mode, &mut rest, MATCH_DEFAULT, 6)?;
        (literals, offsets, match_)
    };

    let mut reader = StreamBitReader::new(rest)?;

    // Initial states: Literals, Offset, Match (RFC 8878 §3.1.1.3.2.1.2).
    let mut literals_state = u16::try_from(
        reader
            .peek_bits(literals_decoder.table_log)
            .ok_or(Error::UnexpectedEof)?,
    )
    .map_err(|_| Error::InvalidHuffmanCode)?;
    reader
        .skip_bits(literals_decoder.table_log)
        .ok_or(Error::UnexpectedEof)?;
    let mut offset_state = u16::try_from(
        reader
            .peek_bits(offsets_decoder.table_log)
            .ok_or(Error::UnexpectedEof)?,
    )
    .map_err(|_| Error::InvalidHuffmanCode)?;
    reader
        .skip_bits(offsets_decoder.table_log)
        .ok_or(Error::UnexpectedEof)?;
    let mut match_state = u16::try_from(
        reader
            .peek_bits(match_decoder.table_log)
            .ok_or(Error::UnexpectedEof)?,
    )
    .map_err(|_| Error::InvalidHuffmanCode)?;
    reader
        .skip_bits(match_decoder.table_log)
        .ok_or(Error::UnexpectedEof)?;

    let mut sequences = Vec::with_capacity(number as usize);
    for i in 0..number {
        // Offset code first.
        let offset_code = offsets_decoder.peek_symbol(offset_state)?;
        let offset_extra = read_bits(&mut reader, offset_code)?;
        let offset_value = offset_value(offset_code, offset_extra)?;
        // Match length.
        let match_len_code = match_decoder.peek_symbol(match_state)?;
        let (baseline, nb_bits) = match_length_params(match_len_code).ok_or(Error::InvalidBlock)?;
        let extra = read_bits(&mut reader, nb_bits)?;
        let match_length = baseline + extra;
        // Literals length.
        let literals_code = literals_decoder.peek_symbol(literals_state)?;
        let (baseline, nb_bits) =
            literals_length_params(literals_code).ok_or(Error::InvalidBlock)?;
        let extra = read_bits(&mut reader, nb_bits)?;
        let literals_length = baseline + extra;

        // Update states (skip for last sequence).
        if i + 1 < number {
            literals_state = literals_decoder.update_state(literals_state, &mut reader)?;
            match_state = match_decoder.update_state(match_state, &mut reader)?;
            offset_state = offsets_decoder.update_state(offset_state, &mut reader)?;
        }

        sequences.push(Sequence {
            literals_length,
            offset_value,
            match_length,
        });
    }

    if !reader.is_end_of_stream() {
        return Err(Error::InvalidHuffmanCode);
    }

    Ok((sequences, reader.remaining()))
}

fn build_decoder(
    mode: u8,
    rest: &mut &[u8],
    default_dist: &[i16],
    default_log: u8,
) -> Result<FseDecoder, Error> {
    match mode {
        0 => {
            let max_symbol_value =
                u8::try_from(default_dist.len() - 1).map_err(|_| Error::InvalidHuffmanTable)?;
            FseDecoder::new(default_log, max_symbol_value, default_dist)
        }
        1 => {
            if rest.is_empty() {
                return Err(Error::UnexpectedEof);
            }
            let symbol = rest[0];
            *rest = &rest[1..];
            Ok(FseDecoder::rle(symbol))
        }
        2 => {
            let (table_log, max_symbol_value, normalized_counter, consumed) =
                parse_fse_table_description(rest)?;
            *rest = &rest[consumed..];
            FseDecoder::new(table_log, max_symbol_value, &normalized_counter)
        }
        _ => Err(Error::Unsupported),
    }
}

fn read_bits(reader: &mut StreamBitReader, n: u8) -> Result<u32, Error> {
    let v = reader.peek_bits(n).ok_or(Error::UnexpectedEof)?;
    reader.skip_bits(n).ok_or(Error::UnexpectedEof)?;
    Ok(v)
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
        let src = vec![8];
        assert_matches!(
            parse_fse_table_description(&src),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn rejects_sum_mismatch() {
        let src = encode_table_description(5, &[1, 1, 31]);
        assert_matches!(
            parse_fse_table_description(&src),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn decode_sequences_rejects_unsupported_modes() {
        let src = encode_table_description(5, &[1, 1, 30]);
        // literals=3 (Repeat) -> unsupported
        assert_matches!(decode_sequences(&src, 3, 0xC0), Err(Error::Unsupported));
        // offsets=3 (Repeat) -> unsupported
        assert_matches!(
            decode_sequences(&src, 3, (2u8 << 6) | (3u8 << 4) | (2u8 << 2)),
            Err(Error::Unsupported)
        );
    }

    #[test]
    fn decode_sequences_truncated_section_errors() {
        let src = encode_table_description(5, &[1, 1, 30]);
        // only 1 byte of table description -> truncated
        assert_matches!(decode_sequences(&src[..1], 3, 0xA8), Err(_));
    }

    #[test]
    fn decode_sequences_rle_mode() {
        // literals=RLE (1), offsets=RLE (1), match=RLE (1)
        // symbols: literals=0 (0 bytes), offset=1 (repeat), match=0 (3 bytes)
        // Bitstream: no initial states (RLE), no extras (codes 0), end mark only.
        let src = vec![0x00u8, 0x00u8, 0x00u8, 0x01u8];
        let (sequences, rest) = decode_sequences(&src, 1, 0x54).unwrap();
        assert_eq!(sequences.len(), 1);
        assert_eq!(sequences[0].literals_length, 0);
        assert_eq!(sequences[0].offset_value, 1);
        assert_eq!(sequences[0].match_length, 3);
        assert_eq!(rest, []);
    }

    #[test]
    fn decode_sequences_predefined_mode_single_sequence() {
        // mode 0 (predefined) for all three symbol types, number=1.
        let literals_decoder = FseDecoder::new(6, 35, LITERALS_DEFAULT).unwrap();
        let offsets_decoder = FseDecoder::new(5, 28, OFFSET_DEFAULT).unwrap();
        let match_decoder = FseDecoder::new(6, 52, MATCH_DEFAULT).unwrap();
        let lit_state = literals_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();
        let off_state = offsets_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();
        let match_state = match_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();

        // Bitstream layout (low address -> high):
        // literals extra (0 bits), match extra (0 bits), offset extra (0 bits),
        // match state (6 bits), offset state (5 bits), literals state (6 bits),
        // end mark (1 bit).
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        container |= u64::from(u32::try_from(match_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= u64::from(u32::try_from(off_state).unwrap()) << bit_pos;
        bit_pos += 5;
        container |= u64::from(u32::try_from(lit_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos.div_ceil(8) {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }

        let (sequences, rest) = decode_sequences(&bytes, 1, 0x00).unwrap();
        assert_eq!(sequences.len(), 1);
        assert_eq!(sequences[0].literals_length, 0);
        assert_eq!(sequences[0].offset_value, 1);
        assert_eq!(sequences[0].match_length, 3);
        assert_eq!(rest, []);
    }
}
