use crate::Error;
use crate::decompress::huffman::{HuffmanDecoder, decode_stream, decode_stream_4};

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

/// Reads `n` bits (LSB-first) from `src` at `*pos`, mapping truncation to `InvalidHuffmanTable`.
fn read_tree_bits(src: &[u8], pos: &mut usize, n: u32) -> Result<u32, Error> {
    let n = n as usize;
    if *pos + n > src.len() * 8 {
        return Err(Error::InvalidHuffmanTable);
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

/// Parses a Huffman tree description.
///
/// Layout: 6-bit max accuracy log (5..=9), then per weight: a 1-bit marker
/// (1 = a weight follows), then either a 0 bit (weight 1) or a 1 bit followed
/// by a 4-bit value (weight 2..=15); a 0 marker ends the tree.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the max accuracy log is out of range, a
/// weight is out of range, or the description is truncated.
pub fn parse_huffman_tree(src: &[u8]) -> Result<(u8, Vec<u8>, &[u8]), Error> {
    let mut pos = 0usize;
    let max_log = read_tree_bits(src, &mut pos, 6)?;
    if !(5..=9).contains(&max_log) {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut weights = Vec::new();
    loop {
        let marker = read_tree_bits(src, &mut pos, 1)?;
        if marker == 0 {
            break;
        }
        let four = read_tree_bits(src, &mut pos, 1)?;
        if four == 0 {
            weights.push(1);
        } else {
            let w = read_tree_bits(src, &mut pos, 4)?;
            if !(2..=15).contains(&w) {
                return Err(Error::InvalidHuffmanTable);
            }
            weights.push(u8::try_from(w).map_err(|_| Error::InvalidHuffmanTable)?);
        }
    }
    if weights.is_empty() {
        return Err(Error::InvalidHuffmanTable);
    }
    let consumed = pos.div_ceil(8);
    Ok((
        u8::try_from(max_log).map_err(|_| Error::InvalidHuffmanTable)?,
        weights,
        &src[consumed..],
    ))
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

    fn tree_desc(max_log: u32, weights: &[u8]) -> Vec<u8> {
        let mut bits: Vec<u32> = Vec::new();
        for i in 0..6 {
            bits.push((max_log >> i) & 1);
        }
        for &w in weights {
            bits.push(1);
            if w == 1 {
                bits.push(0);
            } else {
                bits.push(1);
                for i in 0..4 {
                    bits.push((u32::from(w) >> i) & 1);
                }
            }
        }
        bits.push(0);
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            bytes[i / 8] |= u8::try_from(b).unwrap() << (i % 8);
        }
        bytes
    }

    #[test]
    fn parse_huffman_tree_valid() {
        let src = tree_desc(5, &[1, 1]);
        let (log, weights, rest) = parse_huffman_tree(&src).unwrap();
        assert_eq!(log, 5);
        assert_eq!(weights, vec![1, 1]);
        assert_eq!(rest, []);
    }

    #[test]
    fn parse_huffman_tree_with_higher_weights() {
        let src = tree_desc(6, &[1, 2, 15]);
        let (log, weights, _) = parse_huffman_tree(&src).unwrap();
        assert_eq!(log, 6);
        assert_eq!(weights, vec![1, 2, 15]);
    }

    #[test]
    fn parse_huffman_tree_invalid_max_log() {
        let src = tree_desc(4, &[1, 1]);
        assert_matches!(parse_huffman_tree(&src), Err(Error::InvalidHuffmanTable));
        let src = tree_desc(10, &[1, 1]);
        assert_matches!(parse_huffman_tree(&src), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn parse_huffman_tree_truncated() {
        let src = vec![0x05]; // only 6 bits, no weights
        assert_matches!(parse_huffman_tree(&src), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn parse_huffman_tree_invalid_weight() {
        // weight 0 is not representable (only 1 or 2..=15)
        let mut bits: Vec<u32> = Vec::new();
        for i in 0..6 {
            bits.push((5u32 >> i) & 1);
        }
        bits.push(1); // weight marker
        bits.push(1); // 4-bit form
        for i in 0..4 {
            bits.push((0u32 >> i) & 1); // weight 0 -> invalid
        }
        bits.push(0);
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            bytes[i / 8] |= u8::try_from(b).unwrap() << (i % 8);
        }
        assert_matches!(parse_huffman_tree(&bytes), Err(Error::InvalidHuffmanTable));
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
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        for &sym in symbols.iter().rev() {
            let w = weights[sym as usize];
            let nb_bits = max_bits + 1 - w;
            let code = codes[sym as usize];
            container |= u64::from(code) << bit_pos;
            bit_pos += u32::from(nb_bits);
        }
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
    fn decode_compressed_literals_1_stream() {
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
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
        let weights = [1u8, 1u8];
        let tree = tree_desc(5, &weights);
        let stream = encode_stream(&weights, &[0, 1, 0, 1]);
        let truncated = &stream[..stream.len() - 1];
        let mut src = tree;
        src.extend_from_slice(truncated);
        let compressed_size = u32::try_from(src.len()).unwrap();
        assert_matches!(
            decode_compressed_literals(&src, 4, compressed_size),
            Err(Error::UnexpectedEof)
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
