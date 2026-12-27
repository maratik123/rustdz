//! Block header parsing.

use crate::compress::consts::BLOCKSIZE_MAX;
use crate::error::Error;

/// Block type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// Raw block.
    Raw,
    /// RLE block.
    Rle,
    /// Compressed block.
    Compressed,
}

/// Parsed block header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// Block type.
    pub kind: BlockKind,
    /// Block size (for RLE blocks, the repetition count).
    pub size: u32,
    /// Whether this is the last block in the frame.
    pub last_block: bool,
}

/// Parses a 3-byte block header from `bytes`.
///
/// # Errors
/// Returns an error if the bytes are too short, the block type is reserved, or a raw/RLE block size exceeds `min(window_size, 128 KB)`.
pub fn parse_block_header(bytes: &[u8], window_size: u64) -> Result<(Block, &[u8]), Error> {
    let Some((&[b0, b1, b2], rest)) = bytes.split_first_chunk() else {
        return Err(Error::InvalidBlock);
    };
    let v = u32::from_le_bytes([b0, b1, b2, 0]);
    let last_block = v & 1 == 1;
    let kind = match (v >> 1) & 0x03 {
        0 => BlockKind::Raw,
        1 => BlockKind::Rle,
        2 => BlockKind::Compressed,
        _ => return Err(Error::InvalidBlock),
    };
    let size = v >> 3;
    // RFC 8878 §3.1.1.2.4: every block type is capped at min(window_size, 128 KB).
    // For compressed blocks the header size is the compressed body size, which is
    // still bounded by this same limit.
    if u64::from(size) > window_size.min(u64::from(BLOCKSIZE_MAX)) {
        return Err(Error::InvalidBlock);
    }
    Ok((
        Block {
            kind,
            size,
            last_block,
        },
        rest,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn header(last: bool, kind: u8, size: u32) -> [u8; 3] {
        let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        v.to_le_bytes()[..3].try_into().unwrap()
    }

    #[test]
    fn raw_block() {
        let bytes = header(false, 0, 100);
        let (block, rest) = parse_block_header(&bytes, 1 << 20).unwrap();
        assert_eq!(block.kind, BlockKind::Raw);
        assert_eq!(block.size, 100);
        assert!(!block.last_block);
        assert_eq!(rest, []);
    }

    #[test]
    fn rle_block() {
        let bytes = header(false, 1, 42);
        let (block, _) = parse_block_header(&bytes, 1 << 20).unwrap();
        assert_eq!(block.kind, BlockKind::Rle);
        assert_eq!(block.size, 42);
    }

    #[test]
    fn rle_block_size_exceeds_window_size_rejected() {
        let bytes = header(false, 1, 200_000);
        let err = parse_block_header(&bytes, 100_000).unwrap_err();
        assert_matches!(err, Error::InvalidBlock);
    }

    #[test]
    fn compressed_block_size_exceeds_128k_rejected() {
        let bytes = header(false, 2, 131_073);
        assert_matches!(
            parse_block_header(&bytes, 1 << 30),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn compressed_block() {
        let bytes = header(false, 2, 1000);
        let (block, _) = parse_block_header(&bytes, 1 << 20).unwrap();
        assert_eq!(block.kind, BlockKind::Compressed);
        assert_eq!(block.size, 1000);
    }

    #[test]
    fn last_block_flag() {
        let bytes = header(true, 0, 1);
        let (block, _) = parse_block_header(&bytes, 1 << 20).unwrap();
        assert!(block.last_block);
    }

    #[test]
    fn reserved_type_rejected() {
        let bytes = header(false, 3, 1);
        assert_matches!(
            parse_block_header(&bytes, 1 << 20),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn size_exceeds_window_size_rejected() {
        let bytes = header(false, 0, 200_000);
        assert_matches!(
            parse_block_header(&bytes, 100_000),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn size_exceeds_128k_rejected() {
        let bytes = header(false, 0, 131_073);
        assert_matches!(
            parse_block_header(&bytes, 1 << 30),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn size_at_limit_ok() {
        let bytes = header(false, 0, 131_072);
        let (block, _) = parse_block_header(&bytes, 1 << 30).unwrap();
        assert_eq!(block.size, 131_072);
    }

    #[test]
    fn too_short_rejected() {
        assert_matches!(
            parse_block_header(&[0, 0], 1 << 20),
            Err(Error::InvalidBlock)
        );
    }
}
