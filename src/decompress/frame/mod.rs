//! Shared frame-walk helpers used by bulk and stream decompression.

use crate::cancel::{CancelCheck, NeverCancelled};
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

fn regenerated_size(block: Block, r: &[u8]) -> Result<u64, Error> {
    match block.kind {
        BlockKind::Raw | BlockKind::Rle => Ok(u64::from(block.size)),
        BlockKind::Compressed => {
            let (_, _, regenerated, _, _) =
                parse_literals_header_c(r).map_err(|_| Error::InvalidBlock)?;
            Ok(u64::from(regenerated))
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
        total = total
            .checked_add(regenerated_size(block, r)?)
            .ok_or(Error::InvalidBlock)?;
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
    cancel: impl CancelCheck + Copy,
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
    decompress_all_with_dict(data, single_frame, None, None, None, NeverCancelled)
}

/// Same as [`decompress_all`], but passes the dictionary prefix to each frame
/// (raw dict bytes or prepared-dict content).
pub(crate) fn decompress_all_with_dict(
    data: &[u8],
    single_frame: bool,
    dict: Option<&DictState<'_>>,
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
    cancel: impl CancelCheck + Copy,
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
            frame_total = frame_total
                .checked_add(regenerated_size(block, r)?)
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
mod tests;
