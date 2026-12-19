//! Shared frame-walk helpers used by bulk and stream decompression.

use crate::cancel::CancelFlag;
use crate::decompress::block::{Block, BlockKind, parse_block_header};
use crate::decompress::compressed::{
    CompressedBlock, LiteralBlockKind, decode_compressed_literals, decode_raw_literals,
    decode_rle_literals, decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::{Sequence, execute_with_prev};
use crate::decompress::sequences::{RepeatTables, decode_sequences};
use crate::dict::DictState;
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse::parse_header;

/// Parses the literals block header (C `ZSTD_decodeLiteralsBlock`,
/// `istart[0]` encoding). Returns `(kind, lit_size, lit_csize, rest)` where
/// `lit_csize` is 0 for raw/RLE and the compressed size for compressed blocks,
/// and `rest` is the stream starting at the first byte after the header.
///
/// Delegates to [`parse_literals_header`] but keeps the C-compat flavor: treeless
/// blocks are allowed, and a compressed/treeless block header requires at least 4 bytes.
fn parse_literals_header_c(src: &[u8]) -> Result<(LiteralBlockKind, u32, u32, u32, &[u8]), Error> {
    let (kind, size_format, lit_size, lit_csize, rest) =
        parse_literals_header(src).map_err(|_| Error::InvalidBlock)?;
    if matches!(
        kind,
        LiteralBlockKind::Compressed | LiteralBlockKind::Treeless
    ) && src.len() < 4
    {
        return Err(Error::InvalidBlock);
    }
    Ok((kind, size_format, lit_size, lit_csize, rest))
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

/// Parses the frame header from `data`, returning the header and the bytes after
/// it. Frames starting with the 4-byte magic are parsed after the magic; anything
/// else is parsed as a magicless frame (RFC 8878 §4.2) with the header at offset 0.
///
/// `magicbytes` controls the expectation: `Some(true)` requires the magic header,
/// `Some(false)` rejects magic-bearing frames, `None` accepts both.
fn parse_frame_start(
    data: &[u8],
    magicbytes: Option<bool>,
) -> Result<(crate::format::header::FrameHeader, &[u8]), Error> {
    let has_magic = data.starts_with(&crate::format::magic::MAGIC);
    if let Some(magicbytes) = magicbytes
        && has_magic != magicbytes
    {
        return Err(Error::InvalidHeader);
    }
    if has_magic {
        parse_header(&data[4..])
    } else {
        parse_header(data)
    }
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

// Effective window size: single-segment frames carry no window descriptor, so
// the frame content size is the window (RFC 8878 §3.1.1.1.1.2).
fn effective_window(header: &crate::format::header::FrameHeader) -> u64 {
    if header.single_segment {
        header.content_size.unwrap_or(0)
    } else {
        header.window_size
    }
}

/// Walks the blocks in a frame body (`body` is the bytes after the frame header).
/// `f` is called with each parsed block, its consumed byte count, and the body
/// remainder starting at the block payload (bytes after the block header).
/// Returns the body remainder after the last block (checksum bytes not included).
fn walk_frame_body<'a>(
    header: &crate::format::header::FrameHeader,
    body: &'a [u8],
    mut f: impl FnMut(Block, usize, &'a [u8]) -> Result<(), Error>,
) -> Result<&'a [u8], Error> {
    let mut r = body;
    loop {
        let (block, rest2) = parse_block_header(r, effective_window(header))?;
        r = rest2;
        let consumed = block_consumed(block, r)?;
        f(block, consumed, r)?;
        r = &r[consumed..];
        if block.last_block {
            return Ok(r);
        }
    }
}

// Sum of block regenerated sizes parsed from block headers, used to fail fast
// when the declared content size is inconsistent with the block structure.
fn regenerated_size_sum(
    rest: &[u8],
    header: &crate::format::header::FrameHeader,
) -> Result<u64, Error> {
    let mut total = 0u64;
    walk_frame_body(header, rest, |block, _consumed, r| {
        let regenerated = match block.kind {
            BlockKind::Raw | BlockKind::Rle => u64::from(block.size),
            BlockKind::Compressed => {
                let (_, _, regenerated, _, _) =
                    parse_literals_header_c(r).map_err(|_| Error::InvalidBlock)?;
                u64::from(regenerated)
            }
        };
        total = total.checked_add(regenerated).ok_or(Error::InvalidBlock)?;
        Ok(())
    })?;
    Ok(total)
}

fn prepared_prefix(bytes: &[u8], full_magic: bool) -> &[u8] {
    if full_magic && bytes.len() >= 8 {
        &bytes[8..]
    } else {
        bytes
    }
}

/// Reference-window prefix from the dictionary: raw bytes verbatim; prepared
/// dict content after its 8-byte magic+dictID header (mirrors
/// `compress::frame::dict_prefix`).
fn dict_prefix<'a>(dict: &'a DictState<'a>) -> &'a [u8] {
    match dict {
        DictState::Raw(b) => b,
        DictState::Prepared(d) => prepared_prefix(d.bytes(), d.full_magic()),
        DictState::DecoderPrepared(d) => prepared_prefix(d.bytes(), d.full_magic()),
    }
}

/// Rejects the frame when its window size exceeds the expected bound.
const fn check_window_log_max(
    header: &crate::format::header::FrameHeader,
    max_log: Option<u32>,
) -> Result<(), Error> {
    if let Some(log) = max_log
        && header.window_size > (1u64 << log)
    {
        return Err(Error::InvalidHeader);
    }
    Ok(())
}

struct DecodedLiterals<'a> {
    literals: Vec<u8>,
    rest: &'a [u8],
    weights: Option<Vec<u8>>,
}

/// Literal decode stage: returns literals, rest after literals, and a new
/// Huffman-weights vector if this was a compressed literals block.
fn decode_literals<'a>(
    block_src: &'a [u8],
    prev_weights: Option<&Vec<u8>>,
) -> Result<DecodedLiterals<'a>, Error> {
    let (lit_kind, size_format, regenerated, compressed, lit_rest) =
        parse_literals_header_c(block_src).map_err(|_| Error::InvalidBlock)?;
    match lit_kind {
        LiteralBlockKind::Raw => {
            let (literals, rest) =
                decode_raw_literals(lit_rest, regenerated).map_err(|_| Error::InvalidBlock)?;
            Ok(DecodedLiterals {
                literals,
                rest,
                weights: None,
            })
        }
        LiteralBlockKind::Rle => {
            let (literals, rest) =
                decode_rle_literals(lit_rest, regenerated).map_err(|_| Error::InvalidBlock)?;
            Ok(DecodedLiterals {
                literals,
                rest,
                weights: None,
            })
        }
        LiteralBlockKind::Compressed => {
            let block = decode_compressed_literals(lit_rest, regenerated, compressed, size_format)
                .map_err(|_| Error::InvalidBlock)?;
            let CompressedBlock {
                literals,
                rest,
                weights,
            } = block;
            Ok(DecodedLiterals {
                literals,
                rest,
                weights: Some(weights),
            })
        }
        LiteralBlockKind::Treeless => {
            // RFC 8878 §3.1.1.2.2: treeless literals reuse the Huffman tree
            // from the previous block, which is not present here.
            let weights = prev_weights.ok_or(Error::InvalidBlock)?;
            let (literals, rest) =
                decode_treeless_literals(lit_rest, regenerated, compressed, weights, size_format)
                    .map_err(|_| Error::InvalidBlock)?;
            Ok(DecodedLiterals {
                literals,
                rest,
                weights: None,
            })
        }
    }
}

/// Sequence decode stage: returns sequences and the stream rest.
fn decode_sequences_stage<'a>(
    seq_src: &'a [u8],
    last: &mut Option<RepeatTables>,
) -> Result<(Vec<Sequence>, &'a [u8]), Error> {
    let (seq_count, modes, seq_rest) =
        parse_sequences_header(seq_src).map_err(|_| Error::InvalidBlock)?;
    if seq_count == 0 {
        return Ok((Vec::new(), seq_rest));
    }
    let (sequences, rest_after, resolved) =
        decode_sequences(seq_rest, seq_count, modes, last.as_ref())
            .map_err(|_| Error::InvalidBlock)?;
    *last = Some(resolved);
    Ok((sequences, rest_after))
}

/// Decodes a compressed block: literals, sequences, and match expansion.
/// Returns the stream after this block.
fn decode_compressed_block<'a>(
    rest: &'a [u8],
    consumed: usize,
    header: &crate::format::header::FrameHeader,
    dict: Option<&DictState<'_>>,
    last: &mut Option<RepeatTables>,
    prev_weights: &mut Option<Vec<u8>>,
    out: &mut Vec<u8>,
) -> Result<&'a [u8], Error> {
    let block_src = &rest[..consumed];
    let decoded = decode_literals(block_src, prev_weights.as_ref())?;
    let literals = decoded.literals;
    let seq_rest = decoded.rest;
    if let Some(w) = decoded.weights {
        *prev_weights = Some(w);
    }
    let (sequences, rest_after) = decode_sequences_stage(seq_rest, last)?;
    if !rest_after.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let mut prev = match dict {
        Some(d) => dict_prefix(d).to_vec(),
        None => Vec::new(),
    };
    prev.extend_from_slice(out);
    let block_out = execute_with_prev(&prev, &literals, &sequences, effective_window(header))
        .map_err(|_| Error::InvalidBlock)?;
    out.extend_from_slice(&block_out);
    Ok(&rest[consumed..])
}

/// Decompresses `data`, verifying the frame header's dictId (if present)
/// against `expected_dict_id`. A raw dictionary carries no dictId check.
/// `dict` supplies the reference window prefix (raw bytes or prepared-dict
/// content) used for match expansion; entropy tables are not consulted.
/// `window_log_max` (when set) rejects frames whose window size exceeds the bound.
pub(crate) fn decompress_frame_with_dict(
    data: &[u8],
    out: &mut Vec<u8>,
    expected_dict_id: Option<u32>,
    dict: Option<&DictState<'_>>,
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
    cancel: &CancelFlag,
) -> Result<usize, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (header, rest) = parse_frame_start(data, magicbytes)?;
    check_window_log_max(&header, window_log_max)?;
    if let Some(id) = header.dict_id
        && expected_dict_id.is_some_and(|e| e != id)
    {
        return Err(Error::InvalidHeader);
    }
    let start = out.len();
    if let Some(size) = header.content_size {
        // Cheap fail-fast: the declared content size can never be smaller than the
        // literals produced by the block structure (match expansion can only add bytes).
        let literals_sum = regenerated_size_sum(rest, &header)?;
        if literals_sum > size {
            return Err(Error::InvalidHeader);
        }
    }
    let mut last: Option<RepeatTables> = None;
    let mut prev_weights: Option<Vec<u8>> = None;
    let rest_after = walk_frame_body(&header, rest, |block, consumed, r| {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match block.kind {
            BlockKind::Raw => out.extend_from_slice(&r[..consumed]),
            BlockKind::Rle => {
                let Some(&byte) = r.first() else {
                    return Err(Error::InvalidBlock);
                };
                out.extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                decode_compressed_block(
                    r,
                    consumed,
                    &header,
                    dict,
                    &mut last,
                    &mut prev_weights,
                    out,
                )?;
            }
        }
        Ok(())
    })?;
    let mut rest = rest_after;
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
    decompress_all_with_dict(data, single_frame, None, None, None, CancelFlag::NEVER)
}

/// Same as [`decompress_all`], but passes the dictionary prefix to each frame
/// (raw dict bytes or prepared-dict content).
pub(crate) fn decompress_all_with_dict(
    data: &[u8],
    single_frame: bool,
    dict: Option<&DictState<'_>>,
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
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
        let frame_len = match dict {
            None => decompress_frame_with_dict(
                rest,
                &mut out,
                None,
                None,
                window_log_max,
                magicbytes,
                cancel,
            )?,
            Some(d) => {
                let expected_dict_id = match d {
                    DictState::Prepared(p) if p.full_magic() => Some(p.dict_id()),
                    DictState::DecoderPrepared(p) if p.full_magic() => Some(p.dict_id()),
                    _ => None,
                };
                decompress_frame_with_dict(
                    rest,
                    &mut out,
                    expected_dict_id,
                    Some(d),
                    window_log_max,
                    magicbytes,
                    cancel,
                )?
            }
        };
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

/// Exact total decompressed size if every frame in `data` records its content
/// size (via the header FCS field); otherwise `None`. Skippable frames are
/// stepped over without affecting the total.
pub(crate) fn total_decompressed_size(data: &[u8], magicbytes: Option<bool>) -> Option<u64> {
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
        let (header, header_rest) = parse_frame_start(rest, magicbytes).ok()?;
        let content_size = header.content_size?;
        let r = walk_frame_body(&header, header_rest, |_, _, _| Ok(())).ok()?;
        total = total.checked_add(content_size)?;
        let mut len = rest.len() - r.len();
        if header.checksum {
            if r.len() < 4 {
                return None;
            }
            len += 4;
        }
        rest = rest.get(len..)?;
    }
    Some(total)
}

/// Best-effort estimate of the decompressed size.
///
/// Returns the sum of each frame's recorded content size when every frame
/// records one; otherwise the sum of the block regenerated sizes (raw block
/// size, RLE size, or literals regenerated size for compressed blocks). Note
/// that for compressed blocks the regenerated size is the literals count
/// before sequences expand the output, so this is not a guaranteed upper
/// bound — clients must not rely on it for sizing without a recorded content
/// size.
pub(crate) fn upper_bound(data: &[u8], magicbytes: Option<bool>) -> Option<usize> {
    if data.is_empty() {
        return None;
    }
    if let Some(exact) = total_decompressed_size(data, magicbytes) {
        return usize::try_from(exact).ok();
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
        let (header, header_rest) = parse_frame_start(rest, magicbytes).ok()?;
        let mut frame_total = 0u64;
        let r = walk_frame_body(&header, header_rest, |block, _consumed, r| {
            let regenerated = match block.kind {
                BlockKind::Raw | BlockKind::Rle => u64::from(block.size),
                BlockKind::Compressed => {
                    let (_, _, regenerated, _, _) =
                        parse_literals_header_c(r).map_err(|_| Error::InvalidBlock)?;
                    u64::from(regenerated)
                }
            };
            frame_total = frame_total
                .checked_add(regenerated)
                .ok_or(Error::InvalidBlock)?;
            Ok(())
        })
        .ok()?;
        total = total.checked_add(frame_total)?;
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
    use crate::test_util::{direct_tree, encode_stream, prepared_dict_settings, raw_dict_settings};
    use std::assert_matches;
    use std::borrow::Cow;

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
            decompress_frame_with_dict(
                &synthetic_slack_frame(&[0xFF]),
                &mut out,
                None,
                None,
                None,
                None,
                CancelFlag::NEVER
            ),
            Err(Error::InvalidBlock)
        );
    }

    fn compressed_block_body(weights: &[u8], symbols: &[u8], treeless: bool) -> Vec<u8> {
        let stream = encode_stream(weights, symbols);
        let mut body = Vec::new();
        let regenerated = u32::try_from(symbols.len()).unwrap();
        let (kind, tree) = if treeless {
            (3u32, Vec::new())
        } else {
            (2u32, direct_tree(&weights[..weights.len() - 1]))
        };
        // literals header is followed by the literals section (tree + stream):
        // the "compressed" field counts the whole section.
        let compressed = u32::try_from(tree.len() + stream.len()).unwrap();
        // literals header: 2 bits type + 2 bits size_format (0) + 10 bits regenerated + 10 bits compressed
        let v = kind | (regenerated << 4) | (compressed << 14);
        body.extend_from_slice(&v.to_le_bytes()[..3]);
        body.extend_from_slice(&tree);
        body.extend_from_slice(&stream);
        body.push(0x00); // no sequences
        body
    }

    fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
        let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        v.to_le_bytes()[..3].try_into().unwrap()
    }

    fn treeless_frame(weights: &[u8], first: &[u8], second: &[u8]) -> Vec<u8> {
        let body1 = compressed_block_body(weights, first, false);
        let body2 = compressed_block_body(weights, second, true);
        let size1 = u32::try_from(body1.len()).unwrap();
        let size2 = u32::try_from(body2.len()).unwrap();
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00]; // magic, header (window 1024)
        data.extend_from_slice(&block_header(false, 2, size1));
        data.extend_from_slice(&body1);
        data.extend_from_slice(&block_header(true, 2, size2));
        data.extend_from_slice(&body2);
        data
    }

    #[test]
    fn declared_content_size_above_literals_sum_errors() {
        // non-single-segment, FCS=3 (8-byte field), one Raw block of 5 bytes,
        // declared content size 2 -> must fail fast with InvalidHeader.
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0xC0, 0x00];
        data.extend_from_slice(&2u64.to_le_bytes());
        let v = 1u32 | (5u32 << 3);
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.extend_from_slice(b"12345");
        let mut out = Vec::new();
        assert_matches!(
            decompress_frame_with_dict(&data, &mut out, None, None, None, None, CancelFlag::NEVER),
            Err(Error::InvalidHeader)
        );
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn treeless_block_in_second_block_decompresses() {
        let weights = [1u8, 1u8, 2u8];
        let data = treeless_frame(&weights, &[0, 1, 0, 1], &[0, 1, 0, 1, 0, 1]);
        let mut out = Vec::new();
        let len =
            decompress_frame_with_dict(&data, &mut out, None, None, None, None, CancelFlag::NEVER)
                .unwrap();
        assert_eq!(out, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
        assert_eq!(len, data.len());
    }

    #[test]
    fn treeless_block_without_previous_compressed_block_errors() {
        let weights = [1u8, 1u8, 2u8];
        let body = compressed_block_body(&weights, &[0, 1], true);
        let size = u32::try_from(body.len()).unwrap();
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
        data.extend_from_slice(&block_header(true, 2, size));
        data.extend_from_slice(&body);
        let mut out = Vec::new();
        assert_matches!(
            decompress_frame_with_dict(&data, &mut out, None, None, None, None, CancelFlag::NEVER),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn frame_with_dict_id_matches_and_mismatches() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::EncoderDictionary;
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"hello world";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            0,
            &prepared_dict_settings(&dict, data),
            CancelFlag::NEVER,
        )
        .unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0xCAFE_BABE));

        let mut out = Vec::new();
        decompress_frame_with_dict(
            &frame,
            &mut out,
            Some(0xCAFE_BABE),
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);

        let mut out2 = Vec::new();
        assert_matches!(
            decompress_frame_with_dict(
                &frame,
                &mut out2,
                Some(0x1234_5678),
                None,
                None,
                None,
                CancelFlag::NEVER
            ),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn raw_dict_frame_has_no_dict_id_check() {
        use crate::compress::encode_frame_with_settings;
        let data = b"hello world";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            0,
            &raw_dict_settings(b"raw", data),
            CancelFlag::NEVER,
        )
        .unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());

        let mut out = Vec::new();
        decompress_frame_with_dict(
            &frame,
            &mut out,
            Some(0x1234_5678),
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn raw_dict_roundtrip_through_decompress_all() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::DictState;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let settings = raw_dict_settings(dict, data);
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());

        let out = decompress_all_with_dict(
            &frame,
            false,
            Some(&DictState::Raw(Cow::Borrowed(dict))),
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn prepared_dict_roundtrip_through_decompress_all() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let settings = prepared_dict_settings(&dict, data);
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0xCAFE_BABE));

        let out = decompress_all_with_dict(
            &frame,
            false,
            Some(&DictState::Prepared(&dict)),
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn prepared_dict_with_wrong_dict_id_errors() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut wrong_bytes = bytes.clone();
        wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        let wrong = EncoderDictionary::try_copy(&wrong_bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let settings = prepared_dict_settings(&dict, data);
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let out = decompress_all_with_dict(
            &frame,
            false,
            Some(&DictState::Prepared(&wrong)),
            None,
            None,
            CancelFlag::NEVER,
        );
        assert_matches!(out, Err(Error::InvalidHeader));
    }

    #[test]
    fn compressed_block_without_slack_decodes() {
        let mut out = Vec::new();
        let len = decompress_frame_with_dict(
            &synthetic_slack_frame(&[]),
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, [0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(len, synthetic_slack_frame(&[]).len());
    }
    /// Phase 3.4 P1.5a.2: a treeless block with `size_format=2` (14-bit sizes,
    /// lhlCode=2) must decode via 4-stream `decode_stream_4`.
    const GOLDEN: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/parity/text-l3-2mb.zst"
    ));

    fn build_four_stream_section(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
        let n = symbols.len();
        let segment_size = n.div_ceil(4);
        let mut segments: Vec<Vec<u8>> = Vec::new();
        let mut offset = 0usize;
        while offset < n {
            let end = (offset + segment_size).min(n);
            segments.push(encode_stream(weights, &symbols[offset..end]));
            offset = end;
        }
        let mut body = Vec::new();
        for seg in &segments[..3] {
            body.extend_from_slice(&u16::try_from(seg.len()).unwrap().to_le_bytes());
        }
        for seg in &segments {
            body.extend_from_slice(seg);
        }
        body
    }

    #[test]
    fn treeless_size_format_2_four_stream_decodes() {
        let weights = [1u8, 1u8, 2u8];
        let symbols: Vec<u8> = (0..16).map(|i| i % 3).collect();
        let section = build_four_stream_section(&weights, &symbols);
        let decoded = decode_treeless_literals(
            &section,
            u32::try_from(symbols.len()).unwrap(),
            u32::try_from(section.len()).unwrap(),
            &weights,
            2,
        );
        assert!(
            decoded.is_ok(),
            "4-stream treeless block must decode; got {decoded:?}"
        );
    }

    #[test]
    fn cancelled_flag_aborts_multi_block_decode() {
        let mut data = Vec::new();
        for i in 0..200_000u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let flag = CancelFlag::new();
        flag.store_cancelled();
        let mut out = Vec::new();
        let result = decompress_frame_with_dict(&frame, &mut out, None, None, None, None, &flag);
        assert_matches!(result, Err(Error::Cancelled));
    }

    #[test]
    fn never_flag_decodes_multi_block_frame_normally() {
        let mut data = Vec::new();
        for i in 0..200_000u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        let len =
            decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
                .unwrap();
        assert!(len > 0);
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn treeless_size_format_2_frame_decodes() {
        let mut out = Vec::new();
        decompress_frame_with_dict(GOLDEN, &mut out, None, None, None, None, CancelFlag::NEVER)
            .expect("frame with treeless size_format=2 block must decode");
    }
    #[test]
    fn upper_bound_empty_is_none() {
        assert_eq!(upper_bound(&[], None), None);
    }

    #[test]
    fn upper_bound_exact_size_when_recorded() {
        let data = b"hello world";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let ub = upper_bound(&frame, None).unwrap();
        assert_eq!(ub, data.len());
    }

    /// Builds a minimal magic+header+raw-block frame (last block, no FCS/checksum).
    fn raw_frame(raw_bytes: &[u8], last: bool) -> Vec<u8> {
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
        data.extend_from_slice(&[0x00, 0x00]); // non-single, window 1024, FCS unknown
        let v = u32::from(last) | (u32::try_from(raw_bytes.len()).unwrap() << 3);
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.extend_from_slice(raw_bytes);
        data
    }

    #[test]
    fn upper_bound_unknown_content_size_sums_block_sizes() {
        let frame = raw_frame(b"12345", true);
        let ub = upper_bound(&frame, None).unwrap();
        assert_eq!(ub, 5);
    }

    #[test]
    fn upper_bound_compressed_block_regenerated_only() {
        let frame = synthetic_slack_frame(&[]);
        let ub = upper_bound(&frame, None).unwrap();
        assert_eq!(ub, 4);
    }

    #[test]
    fn upper_bound_skippable_then_frame() {
        let frame = raw_frame(b"hello", true);
        let payload = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let mut data = Vec::new();
        data.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        data.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        data.extend_from_slice(&payload);
        data.extend_from_slice(&frame);
        let ub = upper_bound(&data, None).unwrap();
        assert_eq!(ub, 5);
    }

    #[test]
    fn upper_bound_short_data_is_none() {
        assert_eq!(upper_bound(&[1, 2, 3], None), None);
    }

    #[test]
    fn upper_bound_bad_block_header_is_none() {
        // magic + header + fewer than 3 block-header bytes
        let data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x01];
        assert_eq!(upper_bound(&data, None), None);
    }

    #[test]
    fn upper_bound_checksum_with_missing_bytes_is_none() {
        // header with checksum bit: descriptor 0x04 (bit 2), window 1024, FCS unknown
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
        data.extend_from_slice(&[0x04, 0x00]);
        let v = 1u32 | (2u32 << 3);
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.extend_from_slice(b"ab");
        // only 2 bytes after the block, but checksum needs 4
        assert_eq!(upper_bound(&data, None), None);
    }

    #[test]
    fn upper_bound_checksum_frame_steps_over_checksum() {
        // header with checksum bit; block consumes 2 bytes; then 4 checksum bytes follow
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
        data.extend_from_slice(&[0x04, 0x00]);
        let v = 1u32 | (2u32 << 3);
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.extend_from_slice(b"ab");
        data.extend_from_slice(&[0, 0, 0, 0]);
        let ub = upper_bound(&data, None).unwrap();
        assert_eq!(ub, 2);
    }

    #[test]
    fn upper_bound_rle_block_sums_size() {
        let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
        data.extend_from_slice(&[0x00, 0x00]);
        let v = 1u32 | (1u32 << 1) | (5u32 << 3); // last, kind=Rle, size=5
        data.extend_from_slice(&v.to_le_bytes()[..3]);
        data.push(0x41); // RLE byte
        let ub = upper_bound(&data, None).unwrap();
        assert_eq!(ub, 5);
    }
}

#[cfg(test)]
mod magicless_tests {
    use super::*;
    use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};

    fn magicless_frame(data: &[u8]) -> Vec<u8> {
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: Some(false),
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            dict_id: None,
        };
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        assert!(!frame.starts_with(&crate::format::magic::MAGIC));
        frame
    }

    #[test]
    fn magicless_frame_roundtrips() {
        let data = b"hello world";
        let frame = magicless_frame(data);
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn magicless_frame_through_decompress_all() {
        let data = b"hello world, magicless";
        let frame = magicless_frame(data);
        let out = decompress_all(&frame, true).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn invalid_frame_still_errors() {
        let mut out = Vec::new();
        // Descriptor with reserved bit set — neither magic nor a valid magicless header.
        let data = [0x08, 0x00, 0x00];
        assert!(
            decompress_frame_with_dict(&data, &mut out, None, None, None, None, CancelFlag::NEVER)
                .is_err()
        );
        // Too short to parse as a magicless header.
        let data = [0x00];
        assert!(
            decompress_frame_with_dict(&data, &mut out, None, None, None, None, CancelFlag::NEVER)
                .is_err()
        );
    }
}
