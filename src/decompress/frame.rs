//! Shared frame-walk helpers used by bulk and stream decompression.

use crate::decompress::block::{Block, BlockKind, parse_block_header};
use crate::decompress::compressed::{
    LiteralBlockKind, decode_compressed_literals, decode_raw_literals, decode_rle_literals,
    decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::execute_with_prev;
use crate::decompress::sequences::{RepeatTables, decode_sequences};
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse::parse_header;
use crate::format::magic::check_magic;

/// Parses the literals block header (C `ZSTD_decodeLiteralsBlock`,
/// `istart[0]` encoding). Returns `(kind, lit_size, lit_csize, rest)` where
/// `lit_csize` is 0 for raw/RLE and the compressed size for compressed blocks,
/// and `rest` is the stream starting at the first byte after the header.
///
/// Delegates to [`parse_literals_header`] but keeps the C-compat flavor: treeless
/// blocks are rejected, and a compressed block header requires at least 4 bytes.
fn parse_literals_header_c(src: &[u8]) -> Result<(LiteralBlockKind, u32, u32, &[u8]), Error> {
    let (kind, lit_size, lit_csize, rest) =
        parse_literals_header(src).map_err(|_| Error::InvalidBlock)?;
    match kind {
        LiteralBlockKind::Raw | LiteralBlockKind::Rle => Ok((kind, lit_size, lit_csize, rest)),
        LiteralBlockKind::Compressed => {
            if src.len() < 4 {
                return Err(Error::InvalidBlock);
            }
            Ok((kind, lit_size, lit_csize, rest))
        }
        LiteralBlockKind::Treeless => Err(Error::InvalidBlock),
    }
}

/// Skippable frame magic range (RFC 8878 §3.1.2): `0x184D_2A50`–`0x184D_2A5F`.
const SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;
const SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

pub(crate) fn skippable_magic(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&magic) {
        Some(magic)
    } else {
        None
    }
}

/// Parses the frame magic and header from `data`, returning the header and the
/// bytes after the header.
fn parse_frame_start(data: &[u8]) -> Result<(crate::format::header::FrameHeader, &[u8]), Error> {
    check_magic(data)?;
    parse_header(&data[4..])
}

/// Consumes the body of `block` from `rest`, returning the number of bytes consumed.
const fn block_consumed(block: Block, rest: &[u8]) -> Result<usize, Error> {
    let size = block.size as usize;
    match block.kind {
        BlockKind::Raw | BlockKind::Compressed => {
            if rest.len() < size {
                return Err(Error::InvalidBlock);
            }
            Ok(size)
        }
        BlockKind::Rle => {
            if rest.is_empty() {
                return Err(Error::InvalidBlock);
            }
            Ok(1)
        }
    }
}

/// If `rest` starts with a skippable frame magic (RFC 8878 §3.1.2), reads the
/// 8-byte size prefix and the payload, returning the bytes after the skippable
/// section. `Ok(None)` means `rest` is not skippable.
fn skip_skippable(rest: &[u8]) -> Result<Option<&[u8]>, Error> {
    if skippable_magic(rest).is_none() {
        return Ok(None);
    }
    if rest.len() < 8 {
        return Err(Error::InvalidHeader);
    }
    let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
    if rest.len() < 8 + size {
        return Err(Error::InvalidHeader);
    }
    Ok(Some(&rest[8 + size..]))
}

pub(crate) fn decompress_frame(data: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    let (header, mut rest) = parse_frame_start(data)?;
    let start = out.len();
    let mut last: Option<RepeatTables> = None;
    loop {
        let (block, rest2) = parse_block_header(rest, header.window_size)?;
        rest = rest2;
        let consumed = block_consumed(block, rest)?;
        match block.kind {
            BlockKind::Raw => {
                out.extend_from_slice(&rest[..consumed]);
                rest = &rest[consumed..];
            }
            BlockKind::Rle => {
                let Some(&byte) = rest.first() else {
                    return Err(Error::InvalidBlock);
                };
                rest = &rest[1..];
                out.extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                let block_src = &rest[..consumed];
                rest = &rest[consumed..];
                let (lit_kind, regenerated, compressed, lit_rest) =
                    parse_literals_header_c(block_src).map_err(|_| Error::InvalidBlock)?;
                let (literals, seq_rest) = match lit_kind {
                    LiteralBlockKind::Raw => decode_raw_literals(lit_rest, regenerated),
                    LiteralBlockKind::Rle => decode_rle_literals(lit_rest, regenerated),
                    LiteralBlockKind::Compressed => {
                        decode_compressed_literals(lit_rest, regenerated, compressed)
                    }
                    LiteralBlockKind::Treeless => {
                        decode_treeless_literals(lit_rest, regenerated, compressed)
                    }
                }
                .map_err(|_| Error::InvalidBlock)?;
                let (seq_count, modes, seq_rest) =
                    parse_sequences_header(seq_rest).map_err(|_| Error::InvalidBlock)?;
                let (sequences, rest_after) = if seq_count == 0 {
                    (Vec::new(), seq_rest)
                } else {
                    let (sequences, rest_after, resolved) =
                        decode_sequences(seq_rest, seq_count, modes, last.as_ref())
                            .map_err(|_| Error::InvalidBlock)?;
                    last = Some(resolved);
                    (sequences, rest_after)
                };
                if !rest_after.is_empty() {
                    return Err(Error::InvalidBlock);
                }
                let block_out = execute_with_prev(out.as_slice(), &literals, &sequences)
                    .map_err(|_| Error::InvalidBlock)?;
                out.extend_from_slice(&block_out);
            }
        }
        if block.last_block {
            break;
        }
    }
    if header.checksum {
        let expected = parse_checksum(rest)?;
        verify_checksum(&out[start..], expected)?;
        rest = &rest[4..];
    }
    if let Some(size) = header.content_size
        && (out.len() - start) as u64 != size
    {
        return Err(Error::InvalidHeader);
    }
    Ok(data.len() - rest.len())
}

pub(crate) fn decompress_all(data: &[u8], single_frame: bool) -> Result<Vec<u8>, Error> {
    if data.is_empty() {
        return Err(Error::InvalidHeader);
    }
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        if let Some(r) = skip_skippable(rest)? {
            rest = r;
            continue;
        }
        let frame_len = decompress_frame(rest, &mut out)?;
        rest = &rest[frame_len..];
        if single_frame {
            if !rest.is_empty() {
                return Err(Error::InvalidHeader);
            }
            break;
        }
    }
    Ok(out)
}

pub(crate) fn upper_bound(data: &[u8]) -> Option<usize> {
    if data.is_empty() {
        return None;
    }
    let mut total = 0u64;
    let mut rest = data;
    while !rest.is_empty() {
        if let Some(r) = skip_skippable(rest).ok()? {
            rest = r;
            continue;
        }
        if rest.len() < 4 {
            return None;
        }
        let (header, header_rest) = parse_frame_start(rest).ok()?;
        let mut r = header_rest;
        let mut frame_total = 0u64;
        loop {
            let (block, r2) = parse_block_header(r, header.window_size).ok()?;
            r = r2;
            let consumed = block_consumed(block, r).ok()?;
            let regenerated = match block.kind {
                BlockKind::Raw | BlockKind::Rle => u64::from(block.size),
                BlockKind::Compressed => {
                    let (_, regenerated, _, _) = parse_literals_header_c(r).ok()?;
                    u64::from(regenerated)
                }
            };
            frame_total = frame_total.checked_add(regenerated)?;
            r = &r[consumed..];
            if block.last_block {
                break;
            }
        }
        let size = header.content_size.unwrap_or(frame_total);
        total = total.checked_add(size)?;
        let mut len = rest.len() - r.len();
        if header.checksum {
            if r.len() < 4 {
                return None;
            }
            len += 4;
        }
        rest = rest.get(len..)?;
    }
    usize::try_from(total).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn synthetic_slack_frame(slack: &[u8]) -> Vec<u8> {
        // Magic, header (non-single-segment, window 1024, no FCS/checksum),
        // one compressed block (last) holding raw literals + 0 sequences + slack.
        let mut body = vec![0x20]; // raw literals, 5-bit size format, size = 4
        body.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        body.push(0x00); // no sequences
        body.extend_from_slice(slack);
        let size = u32::try_from(body.len()).unwrap();
        let v = 1u32 | (2u32 << 1) | (size << 3);
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.extend_from_slice(&body);
        data
    }

    #[test]
    fn compressed_block_with_trailing_slack_is_rejected() {
        let mut out = Vec::new();
        assert_matches!(
            decompress_frame(&synthetic_slack_frame(&[0xFF]), &mut out),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn compressed_block_without_slack_decodes() {
        let mut out = Vec::new();
        let len = decompress_frame(&synthetic_slack_frame(&[]), &mut out).unwrap();
        assert_eq!(out, [0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(len, synthetic_slack_frame(&[]).len());
    }
}
