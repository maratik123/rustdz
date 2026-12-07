use crate::Error;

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

/// Reads `n` bits (LSB-first, little-endian convention) from `src` at bit position `*pos`.
fn read_bits(src: &[u8], pos: &mut usize, n: u32) -> Result<u32, Error> {
    if *pos + n as usize > src.len() * 8 {
        return Err(Error::InvalidBlock);
    }
    let mut value = 0u32;
    for i in 0..n {
        let bit = (src[(*pos + i as usize) / 8] >> ((*pos + i as usize) % 8)) & 1;
        value |= u32::from(bit) << i;
    }
    *pos += n as usize;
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
}
