use crate::Error;
use crate::decompress::fse::{FseDecoder, parse_ncount_body};
use crate::decompress::huffman::{HuffmanDecoder, StreamBitReader, decode_stream, decode_stream_4};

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
    let Some(&byte0) = src.first() else {
        return Err(Error::InvalidBlock);
    };
    if byte0 == 0 {
        // No sequences: the section stops here.
        return Ok((0, 0, &src[1..]));
    }
    let (number, header_len) = if byte0 < 128 {
        (u32::from(byte0), 1usize)
    } else if byte0 < 255 {
        if src.len() < 2 {
            return Err(Error::InvalidBlock);
        }
        (u32::from(byte0 - 128) << 8 | u32::from(src[1]), 2usize)
    } else {
        if src.len() < 3 {
            return Err(Error::InvalidBlock);
        }
        (
            u32::from(src[1]) + (u32::from(src[2]) << 8) + 0x7F00,
            3usize,
        )
    };
    if src.len() < header_len + 1 {
        return Err(Error::InvalidBlock);
    }
    let modes = src[header_len];
    if modes & 0x03 != 0 {
        return Err(Error::InvalidBlock);
    }
    Ok((number, modes, &src[header_len + 1..]))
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
pub fn parse_literals_header(src: &[u8]) -> Result<(LiteralBlockKind, u32, u32, &[u8]), Error> {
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
        LiteralBlockKind::Raw | LiteralBlockKind::Rle => match size_format {
            0 | 2 => {
                // 1-bit format: the "?" bit is part of the size field
                pos -= 1;
                (read_bits(src, &mut pos, 5)?, 0)
            }
            1 => (read_bits(src, &mut pos, 12)?, 0),
            3 => (read_bits(src, &mut pos, 20)?, 0),
            _ => return Err(Error::InvalidBlock),
        },
        LiteralBlockKind::Compressed | LiteralBlockKind::Treeless => match size_format {
            0 | 1 => {
                let r = read_bits(src, &mut pos, 10)?;
                let c = read_bits(src, &mut pos, 10)?;
                (r, c)
            }
            2 => {
                let r = read_bits(src, &mut pos, 14)?;
                let c = read_bits(src, &mut pos, 14)?;
                (r, c)
            }
            3 => {
                let r = read_bits(src, &mut pos, 18)?;
                let c = read_bits(src, &mut pos, 18)?;
                (r, c)
            }
            _ => return Err(Error::InvalidBlock),
        },
    };
    let consumed = pos / 8;
    Ok((kind, regenerated, compressed, &src[consumed..]))
}

/// Parses a Huffman tree description (RFC 8878 §4.2.1 / C reference `HUF_readStats_body`).
///
/// Layout: a 1-byte size header. If `iSize >= 128` (direct mode), the header
/// encodes `oSize = iSize - 127` weights packed two per byte (high nibble for the
/// even symbol, low nibble for the odd symbol). Otherwise (FSE mode), the
/// header is an FSE-compressed `NCount` table describing the weights, decoded
/// with a 6-bit table log.
///
/// Returns `(table_log, weights, rest)` where `weights` includes the implied
/// last symbol (length = number of decoded symbols + 1) and `rest` is the
/// stream after the header.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the header is malformed or truncated.
pub fn parse_huffman_tree(src: &[u8]) -> Result<(u8, Vec<u8>, &[u8]), Error> {
    let Some(&i_size_byte) = src.first() else {
        return Err(Error::InvalidHuffmanTable);
    };
    let mut weights = Vec::new();
    let consumed = if i_size_byte >= 128 {
        // Direct mode.
        let o_size = usize::from(i_size_byte) - 127;
        let i_size = o_size.div_ceil(2);
        if i_size + 1 > src.len() {
            return Err(Error::InvalidHuffmanTable);
        }
        if o_size >= 256 {
            return Err(Error::InvalidHuffmanTable);
        }
        let ip = &src[1..];
        weights.reserve(o_size);
        let mut n = 0;
        while n < o_size {
            weights.push(ip[n / 2] >> 4);
            if n + 1 < o_size {
                weights.push(ip[n / 2] & 15);
            }
            n += 2;
        }
        i_size + 1
    } else {
        // FSE mode.
        let i_size = usize::from(i_size_byte);
        if i_size + 1 > src.len() {
            return Err(Error::InvalidHuffmanTable);
        }
        let (table_log, max_sv, counter, ncount_consumed) =
            parse_ncount_body(&src[1..=i_size], 255)?;
        if table_log > 6 {
            return Err(Error::InvalidHuffmanTable);
        }
        let decoder = FseDecoder::new(table_log, max_sv, &counter[..=usize::from(max_sv)])?;
        let mut reader = StreamBitReader::new(&src[1 + ncount_consumed..=i_size])?;
        let mut out = Vec::new();
        decode_fse_weights(&decoder, &mut reader, 255, &mut out)?;
        weights = out;
        1 + i_size
    };

    // Collect weight stats.
    let mut rank_stats = [0u32; 13];
    let mut weight_total = 0u32;
    for &w in &weights {
        if usize::from(w) > 12 {
            return Err(Error::InvalidHuffmanTable);
        }
        rank_stats[usize::from(w)] += 1;
        weight_total += (1u32 << w) >> 1;
    }
    if weight_total == 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let table_log = weight_total.ilog2() + 1;
    if table_log > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    let rest_total = (1u32 << table_log) - weight_total;
    let verif = 1u32 << rest_total.ilog2();
    let last_weight = rest_total.ilog2() + 1;
    if verif != rest_total {
        return Err(Error::InvalidHuffmanTable);
    }
    weights.push(u8::try_from(last_weight).map_err(|_| Error::InvalidHuffmanTable)?);
    rank_stats[last_weight as usize] += 1;
    if rank_stats[1] < 2 || rank_stats[1] & 1 != 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    Ok((
        u8::try_from(table_log).map_err(|_| Error::InvalidHuffmanTable)?,
        weights,
        &src[consumed..],
    ))
}

fn decode_fse_weights(
    decoder: &FseDecoder,
    reader: &mut StreamBitReader,
    dst_capacity: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let mut state1 = reader.read_bits_unchecked(decoder.table_log);
    let _ = reader.is_unfinished();
    let mut state2 = reader.read_bits_unchecked(decoder.table_log);
    let _ = reader.is_unfinished();
    if reader.is_overflow() {
        return Err(Error::InvalidHuffmanTable);
    }

    let omax = dst_capacity;
    let olimit = omax - 3;

    while reader.is_unfinished() && out.len() < olimit {
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        out.push(decode_symbol(decoder, reader, &mut state2)?);
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        out.push(decode_symbol(decoder, reader, &mut state2)?);
    }

    loop {
        if out.len() > omax - 2 {
            return Err(Error::InvalidHuffmanTable);
        }
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        if reader.is_overflow() {
            out.push(decode_symbol(decoder, reader, &mut state2)?);
            break;
        }
        if out.len() > omax - 2 {
            return Err(Error::InvalidHuffmanTable);
        }
        out.push(decode_symbol(decoder, reader, &mut state2)?);
        if reader.is_overflow() {
            out.push(decode_symbol(decoder, reader, &mut state1)?);
            break;
        }
    }
    Ok(())
}

fn decode_symbol(
    decoder: &FseDecoder,
    reader: &mut StreamBitReader,
    state: &mut u32,
) -> Result<u8, Error> {
    let cell = decoder
        .table
        .get(*state as usize)
        .ok_or(Error::InvalidHuffmanTable)?;
    let low_bits = reader.read_bits_unchecked(cell.nb_bits);
    *state = u32::from(cell.new_state) + low_bits;
    Ok(cell.symbol)
}

/// Decodes Huffman-coded literals (1-stream for `regenerated_size <= 128`,
/// 4-stream otherwise).
///
/// # Errors
/// Returns `InvalidHuffmanTable` for a bad tree, `UnexpectedEof`/`InvalidHuffmanCode`
/// for truncated or invalid streams.
pub fn decode_compressed_literals(
    src: &[u8],
    regenerated_size: u32,
    compressed_size: u32,
) -> Result<(Vec<u8>, &[u8]), Error> {
    let (_log, weights, rest) = parse_huffman_tree(src)?;
    let tree_size = src.len() - rest.len();
    let compressed_size = compressed_size as usize;
    if src.len() < compressed_size || tree_size > compressed_size {
        return Err(Error::UnexpectedEof);
    }
    let stream = &src[tree_size..compressed_size];
    let decoder = HuffmanDecoder::new(&weights)?;
    let literals = if regenerated_size > 128 {
        decode_stream_4(&decoder, stream, regenerated_size as usize)?
    } else {
        decode_stream(&decoder, stream, regenerated_size as usize)?
    };
    Ok((literals, &src[compressed_size..]))
}

/// Decodes Treeless Huffman-coded literals using the default Huffman tree
/// (all 256 symbols with weight 1).
///
/// # Errors
/// Returns `UnexpectedEof`/`InvalidHuffmanCode` for truncated or invalid streams.
pub fn decode_treeless_literals(
    src: &[u8],
    regenerated_size: u32,
    compressed_size: u32,
) -> Result<(Vec<u8>, &[u8]), Error> {
    let compressed_size = compressed_size as usize;
    if src.len() < compressed_size {
        return Err(Error::UnexpectedEof);
    }
    let weights = [1u8; 256];
    let decoder = HuffmanDecoder::new(&weights)?;
    let stream = &src[..compressed_size];
    let literals = decode_stream(&decoder, stream, regenerated_size as usize)?;
    Ok((literals, &src[compressed_size..]))
}

/// Decodes raw literals.
///
/// # Errors
/// Returns `InvalidBlock` if the data is truncated.
pub fn decode_raw_literals(src: &[u8], size: u32) -> Result<(Vec<u8>, &[u8]), Error> {
    let size = size as usize;
    if src.len() < size {
        return Err(Error::InvalidBlock);
    }
    Ok((src[..size].to_vec(), &src[size..]))
}

/// Decodes RLE literals.
///
/// # Errors
/// Returns `InvalidBlock` if the data is truncated.
pub fn decode_rle_literals(src: &[u8], size: u32) -> Result<(Vec<u8>, &[u8]), Error> {
    if src.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let byte = src[0];
    let literals = vec![byte; size as usize];
    Ok((literals, &src[1..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::fse::Cell;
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
        let (kind, regenerated, compressed, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Raw);
        assert_eq!(regenerated, 3);
        assert_eq!(compressed, 0);
        let (literals, rest2) = decode_raw_literals(rest, regenerated).unwrap();
        assert_eq!(literals, vec![1, 2, 3]);
        assert_eq!(rest2, &[9, 9]);
    }

    #[test]
    fn raw_header_9bit() {
        let mut src = header_raw_9bit(300);
        src.extend_from_slice(&vec![7u8; 300]);
        let (kind, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Raw);
        assert_eq!(regenerated, 300);
        let (literals, _) = decode_raw_literals(rest, regenerated).unwrap();
        assert_eq!(literals, vec![7u8; 300]);
    }

    #[test]
    fn rle_header_5bit() {
        let mut src = header_rle_5bit(4);
        src.push(0xAA);
        src.extend_from_slice(&[0xFF]);
        let (kind, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Rle);
        assert_eq!(regenerated, 4);
        let (literals, rest2) = decode_rle_literals(rest, regenerated).unwrap();
        assert_eq!(literals, vec![0xAA; 4]);
        assert_eq!(rest2, &[0xFF]);
    }

    #[test]
    fn rle_header_9bit() {
        let mut src = header_rle_9bit(300);
        src.push(0xFF);
        let (kind, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_eq!(kind, LiteralBlockKind::Rle);
        assert_eq!(regenerated, 300);
        let (literals, _) = decode_rle_literals(rest, regenerated).unwrap();
        assert_eq!(literals, vec![0xFF; 300]);
    }

    #[test]
    fn compressed_header_parse() {
        // Compressed type (2), size_format 00, regenerated 100, compressed 0
        // 2 bits type + 2 bits size_format + 10 bits regenerated + 10 bits compressed = 24 bits
        let v = 2u32 | (100u32 << 4);
        let src = v.to_le_bytes()[..3].to_vec();
        let (kind, regenerated, compressed, _) = parse_literals_header(&src).unwrap();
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
        let (_, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_matches!(
            decode_raw_literals(rest, regenerated),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn rle_truncated_data_rejected() {
        let src = header_rle_5bit(4);
        // no byte
        let (_, regenerated, _, rest) = parse_literals_header(&src).unwrap();
        assert_matches!(
            decode_rle_literals(rest, regenerated),
            Err(Error::InvalidBlock)
        );
    }

    // --- huffman tree description ---

    /// Builds a direct-mode tree header for `weights` (RFC 8878 / C reference).
    fn direct_tree(weights: &[u8]) -> Vec<u8> {
        let o_size = weights.len();
        let mut src = vec![u8::try_from(127 + o_size).unwrap()];
        for (n, &w) in weights.iter().enumerate() {
            if n % 2 == 0 {
                src.push(w << 4);
            } else {
                let last = src.len() - 1;
                src[last] |= w & 0x0F;
            }
        }
        src
    }

    #[test]
    fn parse_huffman_tree_valid() {
        let src = direct_tree(&[1, 1]);
        let (log, weights, rest) = parse_huffman_tree(&src).unwrap();
        assert_eq!(log, 2);
        assert_eq!(weights, vec![1, 1, 2]);
        assert_eq!(rest, []);
    }

    #[test]
    fn parse_huffman_tree_with_higher_weights() {
        let src = direct_tree(&[1, 2, 3]);
        let (log, weights, _) = parse_huffman_tree(&src).unwrap();
        assert_eq!(log, 3);
        assert_eq!(weights, vec![1, 2, 3, 1]);
    }

    #[test]
    fn parse_huffman_tree_invalid_max_log() {
        // weight 13 is out of range (HUF_TABLELOG_MAX = 12)
        let src = direct_tree(&[13]);
        assert_matches!(parse_huffman_tree(&src), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn parse_huffman_tree_truncated() {
        // direct mode: iSize = 127 + 1 = 128, needs 1 byte of weights but only header
        assert_matches!(parse_huffman_tree(&[128]), Err(Error::InvalidHuffmanTable));
        // empty input
        assert_matches!(parse_huffman_tree(&[]), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn parse_huffman_tree_invalid_weight() {
        // weights [2, 2]: weightTotal = 2, tableLog = 2, rest = 2, lastWeight = 2,
        // rankStats[1] = 0 -> invalid
        let src = direct_tree(&[2, 2]);
        assert_matches!(parse_huffman_tree(&src), Err(Error::InvalidHuffmanTable));
    }

    // --- FSE-mode tree description ---

    /// Minimal port of the C `FSE_writeNCount_generic` for building valid
    /// `NCount` headers in tests.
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
                if bit_count > 16 {
                    out.push((bit_stream & 0xFF) as u8);
                    out.push((bit_stream >> 8 & 0xFF) as u8);
                    bit_stream >>= 16;
                    bit_count -= 16;
                }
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
            if bit_count > 16 {
                out.push((bit_stream & 0xFF) as u8);
                out.push((bit_stream >> 8 & 0xFF) as u8);
                bit_stream >>= 16;
                bit_count -= 16;
            }
        }
        assert!(remaining == 1, "invalid normalized distribution");
        // flush remaining bitStream: write (bitCount+7)/8 bytes
        let flush = u32::try_from(bit_count).unwrap().div_ceil(8);
        for i in 0..flush {
            out.push((bit_stream >> (8 * i) & 0xFF) as u8);
        }
        out
    }

    /// Encodes `symbols` with `decoder` (mirrors the fse.rs test helper).
    fn encode_fse_weights(decoder: &FseDecoder, symbols: &[u8]) -> Vec<u8> {
        fn search(table: &[Cell], symbols: &[u8], states: &mut [usize], i: usize) -> bool {
            if i == symbols.len() {
                return true;
            }
            let candidates: Vec<usize> = table
                .iter()
                .enumerate()
                .filter(|(_, c)| c.symbol == symbols[i])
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
                    let range = 1usize << cell.nb_bits;
                    if st >= cell.new_state as usize && st < cell.new_state as usize + range {
                        states[i] = st;
                        if search(table, symbols, states, i + 1) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        let table = &decoder.table;
        let table_log = decoder.table_log;
        let mut states = vec![0usize; symbols.len()];
        assert!(
            search(table, symbols, &mut states, 0),
            "no valid state chain"
        );
        let mut low_bits = vec![0u32; symbols.len()];
        for i in 0..symbols.len().saturating_sub(1) {
            let cell = &table[states[i]];
            let diff = i32::try_from(states[i + 1]).unwrap() - i32::from(cell.new_state);
            low_bits[i] = u32::try_from(diff).unwrap();
        }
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
        let (log, weights, rest) = parse_huffman_tree(&src).unwrap();
        assert_eq!(log, 2);
        assert_eq!(weights, vec![1, 1, 1, 1]);
        assert_eq!(rest, []);
    }

    // --- 1-stream decode ---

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
        let mut bits: Vec<u8> = Vec::new();
        for &sym in symbols.iter().rev() {
            let w = weights[sym as usize];
            let nb_bits = max_bits + 1 - w;
            let code = codes[sym as usize];
            for i in 0..nb_bits {
                bits.push(u8::try_from((code >> i) & 1).unwrap());
            }
        }
        bits.push(1);
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            bytes[i / 8] |= b << (i % 8);
        }
        bytes
    }

    #[test]
    fn decode_compressed_literals_1_stream() {
        let weights = [1u8, 1u8, 2u8];
        let tree = direct_tree(&[1u8, 1u8]);
        let stream = encode_stream(&weights, &[0, 1, 0, 1]);
        let mut src = tree;
        src.extend_from_slice(&stream);
        let compressed_size = u32::try_from(src.len()).unwrap();
        let (literals, rest) = decode_compressed_literals(&src, 4, compressed_size).unwrap();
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
        let (literals, rest) = decode_compressed_literals(&src, 2, compressed_size).unwrap();
        assert_eq!(literals, vec![0, 1]);
        assert_eq!(rest, &[0xAA, 0xBB]);
    }

    fn encode_4stream(weights: &[u8], segments: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        let encoded: Vec<Vec<u8>> = segments
            .iter()
            .map(|seg| encode_stream(weights, seg))
            .collect();
        let mut lengths = [0u16; 3];
        for (i, e) in encoded.iter().enumerate().take(3) {
            lengths[i] = u16::try_from(e.len()).unwrap();
        }
        out.extend_from_slice(&lengths[0].to_le_bytes());
        out.extend_from_slice(&lengths[1].to_le_bytes());
        out.extend_from_slice(&lengths[2].to_le_bytes());
        for e in &encoded {
            out.extend_from_slice(e);
        }
        out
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
        let (literals, rest) = decode_compressed_literals(&src, 129, compressed_size).unwrap();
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
        let (literals, rest) = decode_compressed_literals(&src, 129, compressed_size).unwrap();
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
            decode_compressed_literals(&src, 129, compressed_size),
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
            decode_compressed_literals(&src, 129, compressed_size),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn decode_treeless_literals_default_tree() {
        let weights = [1u8; 256];
        let symbols = [0u8, 1, 2, 3, 4, 5];
        let stream = encode_stream(&weights, &symbols);
        let compressed_size = u32::try_from(stream.len()).unwrap();
        let (literals, rest) = decode_treeless_literals(&stream, 6, compressed_size).unwrap();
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
        let (literals, rest) = decode_treeless_literals(&src, 2, compressed_size).unwrap();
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
            decode_treeless_literals(truncated, 4, compressed_size),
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
            decode_compressed_literals(&src, 4, compressed_size),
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
    fn rest_points_past_header() {
        let src = vec![5, 0x00, 0x11, 0x22];
        let (_, _, rest) = parse_sequences_header(&src).unwrap();
        assert_eq!(rest, &[0x11, 0x22]);
    }
}
