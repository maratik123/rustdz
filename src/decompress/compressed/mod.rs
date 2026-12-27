use crate::decompress::huffman::{HuffmanDecoder, decode_stream, decode_stream_4};
use crate::error::Error;

pub mod fse_decode;

use fse_decode::parse_huffman_tree;

/// Literals block type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralBlockKind {
    /// Raw literals block.
    Raw,
    /// RLE literals block.
    Rle,
    /// Compressed literals block.
    Compressed,
    /// Treeless literals block.
    Treeless,
}

/// Parses a sequences section header.
///
/// # Errors
/// Returns `InvalidBlock` if the header is truncated or malformed (reserved
/// bits set).
pub fn parse_sequences_header(src: &[u8]) -> Result<(u32, u8, &[u8]), Error> {
    let [b0, rest @ ..] = src else {
        return Err(Error::InvalidBlock);
    };
    if *b0 == 0 {
        // No sequences: the section stops here.
        return Ok((0, 0, rest));
    }
    if *b0 < 128 {
        let [modes, after @ ..] = rest else {
            return Err(Error::InvalidBlock);
        };
        if modes & 0x03 != 0 {
            return Err(Error::InvalidBlock);
        }
        return Ok((u32::from(*b0), *modes, after));
    }
    if *b0 < 255 {
        let [b1, after_number @ ..] = rest else {
            return Err(Error::InvalidBlock);
        };
        let number = u32::from(*b0 - 128) << 8 | u32::from(*b1);
        if number == 0 {
            return Ok((0, 0, after_number));
        }
        let [modes, after @ ..] = after_number else {
            return Err(Error::InvalidBlock);
        };
        if modes & 0x03 != 0 {
            return Err(Error::InvalidBlock);
        }
        return Ok((number, *modes, after));
    }
    let [b1, b2, after_number @ ..] = rest else {
        return Err(Error::InvalidBlock);
    };
    let number = u32::from(*b1) + (u32::from(*b2) << 8) + 0x7F00;
    let [modes, after @ ..] = after_number else {
        return Err(Error::InvalidBlock);
    };
    if modes & 0x03 != 0 {
        return Err(Error::InvalidBlock);
    }
    Ok((number, *modes, after))
}

/// Reads `n` bits (LSB-first, little-endian convention) from `src` at bit position `*pos`.
fn read_bits(src: &[u8], pos: &mut usize, n: u32) -> Result<u32, Error> {
    let n = n as usize;
    if *pos + n > src.len() * 8 {
        return Err(Error::InvalidBlock);
    }
    let byte = *pos / 8;
    let bit = *pos % 8;
    let mut buf = [0u8; 4];
    let take = (src.len() - byte).min(4);
    buf[..take].copy_from_slice(&src[byte..byte + take]);
    let raw = u32::from_le_bytes(buf);
    let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
    let value = (raw >> bit) & mask;
    *pos += n;
    Ok(value)
}

/// Parses a literals section header.
///
/// # Errors
/// Returns `InvalidBlock` if the header is truncated or malformed.
pub fn parse_literals_header(
    src: &[u8],
) -> Result<(LiteralBlockKind, u32, u32, u32, &[u8]), Error> {
    let mut pos = 0usize;
    let kind_bits = read_bits(src, &mut pos, 2)?;
    let kind = match kind_bits {
        0 => LiteralBlockKind::Raw,
        1 => LiteralBlockKind::Rle,
        2 => LiteralBlockKind::Compressed,
        3 => LiteralBlockKind::Treeless,
        _ => return Err(Error::InvalidBlock),
    };
    let size_format = read_bits(src, &mut pos, 2)?;
    let (regenerated, compressed) = match kind {
        LiteralBlockKind::Raw | LiteralBlockKind::Rle => {
            let n = match size_format {
                0 | 2 => {
                    // 1-bit format: the "?" bit is part of the size field
                    pos -= 1;
                    5
                }
                1 => 12,
                3 => 20,
                _ => return Err(Error::InvalidBlock),
            };
            (read_bits(src, &mut pos, n)?, 0)
        }
        LiteralBlockKind::Compressed | LiteralBlockKind::Treeless => {
            let n = match size_format {
                0 | 1 => 10,
                2 => 14,
                3 => 18,
                _ => return Err(Error::InvalidBlock),
            };
            let r = read_bits(src, &mut pos, n)?;
            let c = read_bits(src, &mut pos, n)?;
            (r, c)
        }
    };
    let consumed = pos / 8;
    Ok((kind, size_format, regenerated, compressed, &src[consumed..]))
}

/// Decodes Huffman-coded literals (1-stream when lhlCode == 0, 4-stream otherwise).
///
/// Writes the decoded literals into `literals_out` and the Huffman tree weights into `weights_out`.
/// Returns `rest` (the stream after the literals section).
///
/// # Errors
/// Returns `InvalidHuffmanTable` for a bad tree, `UnexpectedEof`/`InvalidHuffmanCode`
/// for truncated or invalid streams.
pub fn decode_compressed_literals<'a>(
    src: &'a [u8],
    regenerated_size: u32,
    compressed_size: u32,
    size_format: u32,
    literals_out: &mut Vec<u8>,
    weights_out: &mut Vec<u8>,
    counter_out: &mut Vec<i16>,
) -> Result<&'a [u8], Error> {
    let (_log, rest) = parse_huffman_tree(src, weights_out, counter_out)?;
    let tree_size = src.len() - rest.len();
    let compressed_size = compressed_size as usize;
    if src.len() < compressed_size || tree_size > compressed_size {
        return Err(Error::UnexpectedEof);
    }
    let stream = &src[tree_size..compressed_size];
    let decoder = HuffmanDecoder::new(weights_out)?;
    // C (ZSTD_decodeLiteralsBlock) keys the stream choice on lhlCode: single
    // stream only when lhlCode == 0; lhlCode 1/2/3 all use 4 streams.
    if size_format == 0 {
        decode_stream(&decoder, stream, regenerated_size as usize, literals_out)?;
    } else {
        decode_stream_4(&decoder, stream, regenerated_size as usize, literals_out)?;
    }
    Ok(&src[compressed_size..])
}

/// Decodes Treeless Huffman-coded literals using the Huffman tree from the
/// previous block.
///
/// # Errors
/// Returns `UnexpectedEof`/`InvalidHuffmanCode` for truncated or invalid streams.
pub fn decode_treeless_literals<'a>(
    src: &'a [u8],
    regenerated_size: u32,
    compressed_size: u32,
    weights: &[u8],
    size_format: u32,
    literals_out: &mut Vec<u8>,
) -> Result<&'a [u8], Error> {
    let compressed_size = compressed_size as usize;
    if src.len() < compressed_size {
        return Err(Error::UnexpectedEof);
    }
    let decoder = HuffmanDecoder::new(weights)?;
    let stream = &src[..compressed_size];
    if size_format == 0 {
        decode_stream(&decoder, stream, regenerated_size as usize, literals_out)?;
    } else {
        decode_stream_4(&decoder, stream, regenerated_size as usize, literals_out)?;
    }
    Ok(&src[compressed_size..])
}

/// Decodes raw literals.
///
/// # Errors
/// Returns `InvalidBlock` if the data is truncated.
pub fn decode_raw_literals<'a>(
    src: &'a [u8],
    size: u32,
    out: &mut Vec<u8>,
) -> Result<&'a [u8], Error> {
    let size = size as usize;
    if src.len() < size {
        return Err(Error::InvalidBlock);
    }
    out.clear();
    out.extend_from_slice(&src[..size]);
    Ok(&src[size..])
}

/// Decodes RLE literals.
///
/// # Errors
/// Returns `InvalidBlock` if the data is truncated.
pub fn decode_rle_literals<'a>(
    src: &'a [u8],
    size: u32,
    out: &mut Vec<u8>,
) -> Result<&'a [u8], Error> {
    if src.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let byte = src[0];
    out.clear();
    out.resize(size as usize, byte);
    Ok(&src[1..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::fse::FseDecoder;
    use crate::test_util::{direct_tree, encode_4stream, encode_stream, low_bits_for, search};
    use std::assert_matches;

    fn header_raw_5bit(size: u32) -> Vec<u8> {
        // 2 bits type (0) + 2 bits size_format (0) + 5 bits regenerated (0..31)
        let v = size << 3;
        vec![u8::try_from(v).unwrap()]
    }

    fn header_raw_9bit(size: u32) -> Vec<u8> {
        // 2 bits type (0) + 2 bits size_format (1) + 12 bits regenerated
        let v = (1u32 << 2) | (size << 4);
        v.to_le_bytes()[..2].to_vec()
    }

    fn header_rle_5bit(size: u32) -> Vec<u8> {
        let v = 1u32 | (size << 3);
        vec![u8::try_from(v).unwrap()]
    }

    fn header_rle_9bit(size: u32) -> Vec<u8> {
        let v = (1u32 << 0) | (1u32 << 2) | (size << 4);
        v.to_le_bytes()[..2].to_vec()
    }

    #[test]
    fn raw_header_5bit() {
        let mut src = header_raw_5bit(3);
        src.extend_from_slice(&[1, 2, 3, 9, 9]);
        let (kind, _, regenerated, compressed, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Raw);
        assert_eq!(regenerated, 3);
        assert_eq!(compressed, 0);
        let mut literals = Vec::new();
        let rest2 = decode_raw_literals(rest, regenerated, &mut literals).unwrap();
        assert_eq!(literals, vec![1, 2, 3]);
        assert_eq!(rest2, &[9, 9]);
    }

    #[test]
    fn raw_header_9bit() {
        let mut src = header_raw_9bit(300);
        src.extend_from_slice(&vec![7u8; 300]);
        let (kind, _, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Raw);
        assert_eq!(regenerated, 300);
        let mut literals = Vec::new();
        decode_raw_literals(rest, regenerated, &mut literals).unwrap();
        assert_eq!(literals, vec![7u8; 300]);
    }

    #[test]
    fn rle_header_5bit() {
        let mut src = header_rle_5bit(4);
        src.push(0xAA);
        src.extend_from_slice(&[0xFF]);
        let (kind, _, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Rle);
        assert_eq!(regenerated, 4);
        let mut literals = Vec::new();
        let rest2 = decode_rle_literals(rest, regenerated, &mut literals).unwrap();
        assert_eq!(literals, vec![0xAA; 4]);
        assert_eq!(rest2, &[0xFF]);
    }

    #[test]
    fn rle_header_9bit() {
        let mut src = header_rle_9bit(300);
        src.push(0xFF);
        let (kind, _, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Rle);
        assert_eq!(regenerated, 300);
        let mut literals = Vec::new();
        decode_rle_literals(rest, regenerated, &mut literals).unwrap();
        assert_eq!(literals, vec![0xFF; 300]);
    }

    #[test]
    fn compressed_header_parse() {
        // Compressed type (2), size_format 00, regenerated 100, compressed 0
        // 2 bits type + 2 bits size_format + 10 bits regenerated + 10 bits compressed = 24 bits
        let v = 2u32 | (100u32 << 4);
        let src = v.to_le_bytes()[..3].to_vec();
        let (kind, _, regenerated, compressed, _) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Compressed);
        assert_eq!(regenerated, 100);
        assert_eq!(compressed, 0);
    }

    #[test]
    fn truncated_header_rejected() {
        assert_matches!(parse_literals_header(&[]), Err(Error::InvalidBlock));
        // 5-bit raw format needs 8 bits; a 1-byte header is valid but a 2-byte-needed
        // 12-bit format is truncated
        assert_matches!(parse_literals_header(&[0x05]), Err(Error::InvalidBlock));
    }

    #[test]
    fn raw_truncated_data_rejected() {
        let mut src = header_raw_5bit(3);
        src.extend_from_slice(&[1, 2]);
        let (_, _, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_matches!(
            decode_raw_literals(rest, regenerated, &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn rle_truncated_data_rejected() {
        let src = header_rle_5bit(4);
        // no byte
        let (_, _, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_matches!(
            decode_rle_literals(rest, regenerated, &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    // --- huffman tree description ---

    #[test]
    fn parse_huffman_tree_valid() {
        let src = direct_tree(&[1, 1]);
        let mut weights = Vec::new();
        let (log, rest) = parse_huffman_tree(&src, &mut weights, &mut Vec::new()).unwrap();
        assert_eq!(log, 2);
        assert_eq!(weights, vec![1, 1, 2]);
        assert_eq!(rest, []);
    }

    #[test]
    fn parse_huffman_tree_with_higher_weights() {
        let src = direct_tree(&[1, 2, 3]);
        let mut weights = Vec::new();
        let (log, _) = parse_huffman_tree(&src, &mut weights, &mut Vec::new()).unwrap();
        assert_eq!(log, 3);
        assert_eq!(weights, vec![1, 2, 3, 1]);
    }

    #[test]
    fn parse_huffman_tree_invalid_max_log() {
        // weight 13 is out of range (HUF_TABLELOG_MAX = 12)
        let src = direct_tree(&[13]);
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn parse_huffman_tree_truncated() {
        // direct mode: iSize = 127 + 1 = 128, needs 1 byte of weights but only header
        assert_matches!(
            parse_huffman_tree(&[128], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
        // empty input
        assert_matches!(
            parse_huffman_tree(&[], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn parse_huffman_tree_invalid_weight() {
        // weights [2, 2]: weightTotal = 2, tableLog = 2, rest = 2, lastWeight = 2,
        // rankStats[1] = 0 -> invalid
        let src = direct_tree(&[2, 2]);
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    // --- FSE-mode tree description ---

    /// Minimal port of the C `FSE_writeNCount_generic` for building valid
    /// `NCount` headers in tests.
    fn flush_16_bytes(out: &mut Vec<u8>, bit_stream: &mut u32, bit_count: &mut i32) {
        if *bit_count > 16 {
            out.push((*bit_stream & 0xFF) as u8);
            out.push((*bit_stream >> 8 & 0xFF) as u8);
            *bit_stream >>= 16;
            *bit_count -= 16;
        }
    }

    fn write_ncount(normalized_counter: &[i16], max_symbol_value: u8, table_log: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let table_size = 1usize << table_log;
        let mut remaining = i32::try_from(table_size).unwrap() + 1;
        let mut threshold = i32::try_from(table_size).unwrap();
        let mut nb_bits = i32::from(table_log) + 1;
        let mut bit_stream = u32::from((table_log - 5) & 0xF);
        let mut bit_count = 4i32;
        let mut symbol = 0usize;
        let alphabet_size = usize::from(max_symbol_value) + 1;
        let mut previous_is_0 = false;

        while symbol < alphabet_size && remaining > 1 {
            if previous_is_0 {
                let mut start = symbol;
                while symbol < alphabet_size && normalized_counter[symbol] == 0 {
                    symbol += 1;
                }
                if symbol == alphabet_size {
                    break;
                }
                while symbol >= start + 24 {
                    start += 24;
                    bit_stream += (0xFFFFu32) << bit_count;
                    out.push((bit_stream & 0xFF) as u8);
                    out.push((bit_stream >> 8 & 0xFF) as u8);
                    bit_stream >>= 16;
                }
                while symbol >= start + 3 {
                    start += 3;
                    bit_stream += (3u32) << bit_count;
                    bit_count += 2;
                }
                bit_stream += u32::try_from(symbol - start).unwrap() << bit_count;
                bit_count += 2;
                flush_16_bytes(&mut out, &mut bit_stream, &mut bit_count);
            }
            {
                let count = i32::from(normalized_counter[symbol]);
                symbol += 1;
                let max = (2 * threshold - 1) - remaining;
                remaining -= count.abs();
                let count = count + 1;
                let mut count = count;
                if count >= threshold {
                    count += max;
                }
                bit_stream += count.cast_unsigned() << bit_count;
                bit_count += nb_bits;
                bit_count -= i32::from(count < max);
                previous_is_0 = count == 1;
                assert!(remaining >= 1, "invalid normalized distribution");
                while remaining < threshold {
                    nb_bits -= 1;
                    threshold >>= 1;
                }
            }
            flush_16_bytes(&mut out, &mut bit_stream, &mut bit_count);
        }
        assert_eq!(remaining, 1, "invalid normalized distribution");
        // flush remaining bitStream: write (bitCount+7)/8 bytes
        let flush = u32::try_from(bit_count).unwrap().div_ceil(8);
        for i in 0..flush {
            out.push((bit_stream >> (8 * i) & 0xFF) as u8);
        }
        out
    }

    /// Encodes `symbols` with `decoder` (mirrors the fse.rs test helper).
    fn encode_fse_weights(decoder: &FseDecoder, symbols: &[u8]) -> Vec<u8> {
        let table = &decoder.table;
        let table_log = decoder.table_log;
        let mut states = vec![0usize; symbols.len()];
        assert!(
            search(table, symbols, &mut states, 0),
            "no valid state chain"
        );
        let low_bits = low_bits_for(&decoder.table, &states);
        let mut bits: Vec<u8> = Vec::new();
        for i in (0..symbols.len()).rev() {
            let cell = &table[states[i]];
            let low = low_bits[i];
            for j in 0..cell.nb_bits {
                bits.push(((low >> j) & 1) as u8);
            }
        }
        let initial = u32::try_from(states[0]).unwrap();
        for j in 0..table_log {
            bits.push(((initial >> j) & 1) as u8);
        }
        bits.push(1);
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            bytes[i / 8] |= b << (i % 8);
        }
        bytes
    }

    #[test]
    fn parse_huffman_tree_fse_mode() {
        // Weights [1, 1, 1] decoded from FSE mode (implied last weight 1).
        let table_log = 5u8;
        let max_symbol_value = 255u8;
        let mut counter = vec![0i16; usize::from(max_symbol_value) + 1];
        counter[1] = 1; // symbol 1 count 1
        counter[2] = 31; // symbol 2 count 31
        // The implied last weight is 1 (symbol 1), so the header must encode
        // counts for symbols 0..=2 with sum 32 = 1 << 5.
        let header = write_ncount(&counter, 255, table_log);
        let decoder = FseDecoder::new(table_log, 2, &[0, 1, 31]).unwrap();
        let symbols = [1u8, 1u8];
        let stream = encode_fse_weights(&decoder, &symbols);
        let i_size = header.len() + stream.len();
        let mut src = vec![u8::try_from(i_size).unwrap()];
        src.extend_from_slice(&header);
        src.extend_from_slice(&stream);
        let mut weights = Vec::new();
        let (log, rest) = parse_huffman_tree(&src, &mut weights, &mut Vec::new()).unwrap();
        assert_eq!(log, 2);
        assert_eq!(weights, vec![1, 1, 1, 1]);
        assert_eq!(rest, []);
    }

    // --- 1-stream decode ---

    #[test]
    fn decode_compressed_literals_1_stream() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let stream = encode_stream(&weights, &[0, 1, 0, 1]);
        let mut src = tree;
        src.extend_from_slice(&stream);
        let compressed_size = u32::try_from(src.len()).unwrap();
        let mut literals = Vec::new();
        let mut weights = Vec::new();
        let rest = decode_compressed_literals(
            &src,
            4,
            compressed_size,
            0,
            &mut literals,
            &mut weights,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(literals, vec![0, 1, 0, 1]);
        assert_eq!(rest, []);
    }

    #[test]
    fn decode_compressed_literals_rest_points_past_section() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let stream = encode_stream(&weights, &[0, 1]);
        let mut src = tree;
        src.extend_from_slice(&stream);
        let compressed_size = u32::try_from(src.len()).unwrap();
        src.extend_from_slice(&[0xAA, 0xBB]); // sequences section
        let mut literals = Vec::new();
        let mut weights = Vec::new();
        let rest = decode_compressed_literals(
            &src,
            2,
            compressed_size,
            0,
            &mut literals,
            &mut weights,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(literals, vec![0, 1]);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    #[test]
    fn decode_compressed_literals_4_stream() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let seg1: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg2: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg3: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg4: Vec<u8> = (0..30u8).map(|i| i % 2).collect();
        let stream = encode_4stream(&weights, &[&seg1, &seg2, &seg3, &seg4]);
        let mut src = tree;
        src.extend_from_slice(&stream);
        let compressed_size = u32::try_from(src.len()).unwrap();
        let mut literals = Vec::new();
        let mut weights = Vec::new();
        let rest = decode_compressed_literals(
            &src,
            129,
            compressed_size,
            1,
            &mut literals,
            &mut weights,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(literals.len(), 129);
        assert_eq!(rest, []);
    }

    #[test]
    fn decode_compressed_literals_4_stream_rest_points_past_section() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let seg1: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg2: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg3: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg4: Vec<u8> = (0..30u8).map(|i| i % 2).collect();
        let stream = encode_4stream(&weights, &[&seg1, &seg2, &seg3, &seg4]);
        let mut src = tree;
        src.extend_from_slice(&stream);
        let compressed_size = u32::try_from(src.len()).unwrap();
        src.extend_from_slice(&[0xAA, 0xBB]);
        let mut literals = Vec::new();
        let mut weights = Vec::new();
        let rest = decode_compressed_literals(
            &src,
            129,
            compressed_size,
            1,
            &mut literals,
            &mut weights,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(literals.len(), 129);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    #[test]
    fn decode_compressed_literals_4_stream_truncated() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let seg1: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg2: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg3: Vec<u8> = (0..33u8).map(|i| i % 2).collect();
        let seg4: Vec<u8> = (0..30u8).map(|i| i % 2).collect();
        let stream = encode_4stream(&weights, &[&seg1, &seg2, &seg3, &seg4]);
        let truncated = &stream[..stream.len() - 1];
        let mut src = tree;
        src.extend_from_slice(truncated);
        let compressed_size = u32::try_from(src.len()).unwrap();
        assert_matches!(
            decode_compressed_literals(
                &src,
                129,
                compressed_size,
                1,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new()
            ),
            Err(Error::UnexpectedEof | Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn decode_compressed_literals_4_stream_invalid_jump_table() {
        let tree = direct_tree(&[1u8, 1u8]);
        let mut src = tree;
        // jump table claiming 100 bytes per stream, but only 4 bytes present
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&100u16.to_le_bytes());
        src.extend_from_slice(&[0u8; 4]);
        let compressed_size = u32::try_from(src.len()).unwrap();
        assert_matches!(
            decode_compressed_literals(
                &src,
                129,
                compressed_size,
                1,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new()
            ),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn decode_treeless_literals_default_tree() {
        let weights = [1u8; 256];
        let symbols = [0u8, 1, 2, 3, 4, 5];
        let stream = encode_stream(&weights, &symbols);
        let compressed_size = u32::try_from(stream.len()).unwrap();
        let mut literals = Vec::new();
        let rest =
            decode_treeless_literals(&stream, 6, compressed_size, &[1u8; 256], 0, &mut literals)
                .unwrap();
        assert_eq!(literals, symbols);
        assert_eq!(rest, []);
    }

    #[test]
    fn decode_treeless_literals_rest_points_past_section() {
        let weights = [1u8; 256];
        let symbols = [0u8, 1];
        let stream = encode_stream(&weights, &symbols);
        let compressed_size = u32::try_from(stream.len()).unwrap();
        let mut src = stream;
        src.extend_from_slice(&[0xAA, 0xBB]);
        let mut literals = Vec::new();
        let rest =
            decode_treeless_literals(&src, 2, compressed_size, &[1u8; 256], 0, &mut literals)
                .unwrap();
        assert_eq!(literals, symbols);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    #[test]
    fn decode_treeless_literals_truncated() {
        let weights = [1u8; 256];
        let symbols = [0u8, 1, 2, 3];
        let stream = encode_stream(&weights, &symbols);
        let truncated = &stream[..stream.len() - 1];
        let compressed_size = u32::try_from(truncated.len()).unwrap();
        assert_matches!(
            decode_treeless_literals(
                truncated,
                4,
                compressed_size,
                &[1u8; 256],
                0,
                &mut Vec::new()
            ),
            Err(Error::UnexpectedEof | Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn decode_compressed_literals_truncated_stream() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let stream = encode_stream(&weights, &[0, 1, 0, 1]);
        let truncated = &stream[..stream.len() - 1];
        let mut src = tree;
        src.extend_from_slice(truncated);
        let compressed_size = u32::try_from(src.len()).unwrap();
        assert_matches!(
            decode_compressed_literals(
                &src,
                4,
                compressed_size,
                0,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut Vec::new()
            ),
            Err(Error::InvalidHuffmanCode)
        );
    }
}

#[cfg(test)]
mod sequences_header_tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn one_byte_number_of_sequences() {
        // byte0 = 5 (< 128), modes byte: literals=0, offsets=1, match=2, reserved=0
        let modes = (1u8 << 4) | (2u8 << 2);
        let src = vec![5, modes];
        let (n, m, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(n, 5);
        assert_eq!(m, modes);
        assert_eq!(rest, []);
    }

    #[test]
    fn two_byte_number_of_sequences() {
        // byte0 = 128 + 1 = 129 (< 255), byte1 = 0x42
        // number = ((129 - 128) << 8) + 0x42 = 0x142 = 322
        let modes = (2u8 << 6) | (3u8 << 2);
        let src = vec![129, 0x42, modes];
        let (n, m, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(n, 0x142);
        assert_eq!(m, modes);
        assert_eq!(rest, []);
    }

    #[test]
    fn three_byte_number_of_sequences() {
        // byte0 = 255, byte1 = 0x01, byte2 = 0x02
        // number = 0x01 + (0x02 << 8) + 0x7F00 = 0x7F01 + 0x200 = 0x7F01 + 512
        // = 32513 + 512 = 33025
        let modes = (3u8 << 6) | (2u8 << 4) | (1u8 << 2);
        let src = vec![255, 0x01, 0x02, modes];
        let (n, m, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(n, 0x01 + (0x02u32 << 8) + 0x7F00);
        assert_eq!(m, modes);
        assert_eq!(rest, []);
    }

    #[test]
    fn modes_byte_layout() {
        // literals=3 (bits 7-6), offsets=2 (bits 5-4), match=1 (bits 3-2), reserved=0
        let modes = (3u8 << 6) | (2u8 << 4) | (1u8 << 2);
        let src = vec![1, modes];
        let (_, m, _) = parse_sequences_header(&src).unwrap();
        assert_eq!((m >> 6) & 0x3, 3);
        assert_eq!((m >> 4) & 0x3, 2);
        assert_eq!((m >> 2) & 0x3, 1);
        assert_eq!(m & 0x3, 0);
    }

    #[test]
    fn reserved_bits_rejected() {
        let src = vec![1, 0x01]; // reserved bit set
        assert_matches!(parse_sequences_header(&src), Err(Error::InvalidBlock));
    }

    #[test]
    fn truncated_header_rejected() {
        assert_matches!(parse_sequences_header(&[]), Err(Error::InvalidBlock));
        // byte0 = 129 needs 2 bytes for number + 1 mode byte
        assert_matches!(parse_sequences_header(&[129]), Err(Error::InvalidBlock));
        assert_matches!(
            parse_sequences_header(&[129, 0x42]),
            Err(Error::InvalidBlock)
        );
        // byte0 = 255 needs 3 bytes for number + 1 mode byte
        assert_matches!(
            parse_sequences_header(&[255, 0x01]),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn zero_sequences_stops_section() {
        let src = vec![0, 0xAA, 0xBB];
        let (n, _, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(n, 0);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    #[test]
    fn two_byte_zero_sequence_count_stops_section() {
        // byte0 = 128 (>= 128, < 255), byte1 = 0x00 => number = 0
        let src = vec![128, 0x00, 0xAA, 0xBB];
        let (n, _, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(n, 0);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    #[test]
    fn rest_points_past_header() {
        let src = vec![5, 0x00, 0x11, 0x22];
        let (_, _, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(rest, &[0x11, 0x22]);
    }
}
