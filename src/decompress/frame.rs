//! Shared frame-walk helpers used by bulk and stream decompression.

use crate::decompress::block::{BlockKind, parse_block_header};
use crate::decompress::compressed::{
    LiteralBlockKind, decode_compressed_literals, decode_raw_literals, decode_rle_literals,
    decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::execute as execute_literals;
use crate::decompress::sequences::decode_sequences;
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse_header;
use crate::format::magic::check_magic;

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

pub(crate) fn decompress_frame(data: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    check_magic(data)?;
    let (header, mut rest) = parse_header(&data[4..])?;
    let start = out.len();
    loop {
        let (block, rest2) = parse_block_header(rest, header.window_size)?;
        rest = rest2;
        match block.kind {
            BlockKind::Raw => {
                let size = block.size as usize;
                if rest.len() < size {
                    return Err(Error::InvalidBlock);
                }
                out.extend_from_slice(&rest[..size]);
                rest = &rest[size..];
            }
            BlockKind::Rle => {
                let Some(&byte) = rest.first() else {
                    return Err(Error::InvalidBlock);
                };
                rest = &rest[1..];
                out.extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                let (lit_kind, regenerated, compressed, lit_rest) =
                    parse_literals_header(rest).map_err(|_| Error::InvalidBlock)?;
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
                let (sequences, seq_rest_after) = if seq_count == 0 {
                    (Vec::new(), seq_rest)
                } else {
                    let (sequences, rest) = decode_sequences(seq_rest, seq_count, modes)?;
                    let consumed = seq_rest.len() - rest.len();
                    (sequences, &seq_rest[consumed..])
                };
                let block_out =
                    execute_literals(&literals, &sequences).map_err(|_| Error::InvalidBlock)?;
                out.extend_from_slice(&block_out);
                rest = seq_rest_after;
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
        if skippable_magic(rest).is_some() {
            if rest.len() < 8 {
                return Err(Error::InvalidHeader);
            }
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            if rest.len() < 8 + size {
                return Err(Error::InvalidHeader);
            }
            rest = &rest[8 + size..];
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
        if skippable_magic(rest).is_some() {
            if rest.len() < 8 {
                return None;
            }
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            if rest.len() < 8 + size {
                return None;
            }
            rest = &rest[8 + size..];
            continue;
        }
        if rest.len() < 4 {
            return None;
        }
        check_magic(rest).ok()?;
        let (header, header_rest) = parse_header(&rest[4..]).ok()?;
        let mut r = header_rest;
        let mut frame_total = 0u64;
        loop {
            let (block, r2) = parse_block_header(r, header.window_size).ok()?;
            r = r2;
            let consumed = match block.kind {
                BlockKind::Raw | BlockKind::Compressed => block.size as usize,
                BlockKind::Rle => 1,
            };
            if r.len() < consumed {
                return None;
            }
            let regenerated = match block.kind {
                BlockKind::Raw | BlockKind::Rle => u64::from(block.size),
                BlockKind::Compressed => {
                    let (_, regenerated, _, _) = parse_literals_header(r).ok()?;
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
