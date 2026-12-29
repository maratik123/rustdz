//! Shared frame-walk helpers used by bulk and stream decompression.

use crate::cancel::{CancelCheck, NeverCancelled};
use crate::decompress::block::{Block, BlockKind, parse_block_header};
use crate::decompress::compressed::{
    LiteralBlockKind, decode_compressed_literals, decode_raw_literals, decode_rle_literals,
    decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::execute_with_prev;
use crate::decompress::sequences::{RepeatTables, decode_sequences};
use crate::dict::state::{DictState, build_dict_entropy, dict_prefix, full_dict_bytes};
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse::parse_header;
use crate::workspace::DecompressWorkspace;
use std::num::NonZeroU8;
use std::num::NonZeroU32;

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
    let magic_bytes = bytes.first_chunk::<4>()?;
    let magic = u32::from_le_bytes(*magic_bytes);
    (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX)
        .contains(&magic)
        .then_some(magic)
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
    // Magic present implies at least 4 bytes, but the 8-byte size prefix
    // is still required; non-skippable short inputs were handled above.
    let Some((header, payload)) = rest.split_first_chunk::<8>() else {
        return Err(Error::InvalidHeader);
    };
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let Some((_, after)) = payload.split_at_checked(size) else {
        return Err(Error::InvalidHeader);
    };
    Ok(Some(after))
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

/// Effective decoded-block cap: `min(window_size, BLOCKSIZE_MAX)`,
/// further shrunk by `max_block_size` when set (`0` = default), mirroring
/// `IncrementalDecoder::effective_block_cap` / C `MIN(blockSizeMax,
/// maxBlockSizeParam)` at header time.
fn effective_block_cap(header: &crate::format::header::FrameHeader, max_block_size: u32) -> u64 {
    let cap = header
        .window_size
        .min(u64::from(crate::compress::consts::BLOCKSIZE_MAX));
    if max_block_size != 0 {
        cap.min(u64::from(max_block_size))
    } else {
        cap
    }
}

/// Rejects the frame when its window size exceeds the expected byte bound
/// (C `ZSTD_DCtx_setMaxWindowSize`: exact `header.window_size > maxWindowSize`
/// compare in the stream header check).
pub(crate) const fn check_max_window_size(
    header: &crate::format::header::FrameHeader,
    max_window_size: Option<u64>,
) -> Result<(), Error> {
    if let Some(cap) = max_window_size
        && header.window_size > cap
    {
        return Err(Error::InvalidHeader);
    }
    Ok(())
}

/// Converts a log-based window bound (compat `set_window_log_max` API) to
/// the byte cap used by the internal decoders: `1 << log`.
pub(crate) const fn window_log_max_bytes(log: Option<NonZeroU8>) -> Option<u64> {
    match log {
        Some(l) => Some(1u64 << l.get()),
        None => None,
    }
}

/// Literal decode stage: writes the decoded literals into the workspace,
/// storing the rest of the block after the literals section.
pub(crate) fn decode_literals_into<'a>(
    block_src: &'a [u8],
    workspace: &mut DecompressWorkspace,
) -> Result<&'a [u8], Error> {
    let (lit_kind, size_format, regenerated, compressed, lit_rest) =
        parse_literals_header_c(block_src).map_err(|_| Error::InvalidBlock)?;
    match lit_kind {
        LiteralBlockKind::Raw => {
            decode_raw_literals(lit_rest, regenerated, &mut workspace.literals_buf)
                .map_err(|_| Error::InvalidBlock)
        }
        LiteralBlockKind::Rle => {
            decode_rle_literals(lit_rest, regenerated, &mut workspace.literals_buf)
                .map_err(|_| Error::InvalidBlock)
        }
        LiteralBlockKind::Compressed => {
            let rest = decode_compressed_literals(
                lit_rest,
                regenerated,
                compressed,
                size_format,
                &mut workspace.literals_buf,
                &mut workspace.huf_weights,
                &mut workspace.fse_normalized,
            )
            .map_err(|_| Error::InvalidBlock)?;
            Ok(rest)
        }
        LiteralBlockKind::Treeless => {
            // RFC 8878 §3.1.1.2.2: treeless literals reuse the Huffman tree
            // from the previous block.
            if workspace.huf_weights.is_empty() {
                return Err(Error::InvalidBlock);
            }
            let weights = &workspace.huf_weights;
            let lit_rest = decode_treeless_literals(
                lit_rest,
                regenerated,
                compressed,
                weights,
                size_format,
                &mut workspace.literals_buf,
            )
            .map_err(|_| Error::InvalidBlock)?;
            Ok(lit_rest)
        }
    }
}

/// Sequence decode stage: writes sequences into the workspace and stores the
/// resolved tables in `last` for mode-3 (Repeat) reuse by the next block.
pub(crate) fn decode_sequences_into<'a>(
    seq_src: &'a [u8],
    workspace: &mut DecompressWorkspace,
    last: &mut Option<RepeatTables>,
) -> Result<&'a [u8], Error> {
    let (seq_count, modes, seq_rest) =
        parse_sequences_header(seq_src).map_err(|_| Error::InvalidBlock)?;
    if seq_count == 0 {
        workspace.sequences.clear();
        return Ok(seq_rest);
    }
    let (tables, rest_after) = decode_sequences(
        seq_rest,
        seq_count,
        modes,
        last.as_ref(),
        &mut workspace.sequences,
    )
    .map_err(|_| Error::InvalidBlock)?;
    *last = Some(tables);
    Ok(rest_after)
}

/// Decodes a compressed block: literals, sequences, and match expansion.
/// `workspace.window` starts with the reference window (dictionary prefix
/// plus the output accumulated so far in this frame); block output is
/// appended to it. Returns the stream after this block.
pub(crate) fn decode_compressed_block<'a>(
    rest: &'a [u8],
    consumed: usize,
    header: &crate::format::header::FrameHeader,
    workspace: &mut DecompressWorkspace,
    last: &mut Option<RepeatTables>,
) -> Result<&'a [u8], Error> {
    let block_src = &rest[..consumed];
    let seq_rest = decode_literals_into(block_src, workspace)?;
    let rest_after = decode_sequences_into(seq_rest, workspace, last)?;
    if !rest_after.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let reference = workspace.window.len();
    execute_with_prev(
        &mut workspace.window,
        &workspace.literals_buf,
        &workspace.sequences,
        effective_window(header),
        reference,
    )
    .map_err(|_| Error::InvalidBlock)?;
    Ok(&rest[consumed..])
}
/// Seeds first-block entropy from a full-magic prepared dictionary
/// (C `ZSTD_loadDEntropy`), mirroring `IncrementalDecoder::decode_frame_header`:
/// `workspace.huf_weights` and `*last` are set from `build_dict_entropy`
/// over the bytes after the 8-byte magic + dictID header. Raw and
/// non-magic dictionaries are a no-op.
/// # Errors
///
/// Returns `Error::InvalidDictionary` when the prepared dict's entropy
/// header is corrupt or truncated.
pub(crate) fn seed_dict_entropy(
    dict: Option<&DictState<'_>>,
    workspace: &mut DecompressWorkspace,
    last: &mut Option<RepeatTables>,
) -> Result<(), Error> {
    let Some(dict) = dict else {
        return Ok(());
    };
    let Some(bytes) = full_dict_bytes(dict) else {
        return Ok(());
    };
    let Some(rest) = bytes.get(8..) else {
        return Ok(());
    };
    let entropy = build_dict_entropy(rest)?;
    workspace.huf_weights = entropy.huf_weights;
    *last = Some(entropy.tables);
    Ok(())
}

/// Inputs for a single-frame decompression pass: the frame bytes, the
/// caller-owned output buffer, the expected dictId/window bound/magic expectation.
pub(crate) struct DecompressInput<'a, C> {
    pub data: &'a [u8],
    pub out: &'a mut Vec<u8>,
    pub expected_dict_id: Option<NonZeroU32>,
    pub dict: Option<&'a DictState<'a>>,
    pub max_window_size: Option<u64>,
    pub magicbytes: Option<bool>,
    pub max_block_size: u32,
    pub cancel: C,
}

/// Decompresses `data`, verifying the frame header's dictId (if present)
/// against `expected_dict_id`. A raw dictionary carries no dictId check.
/// `dict` supplies the reference window prefix (raw bytes or prepared-dict
/// content) used for match expansion, and — for full-magic prepared
/// dictionaries — seeds first-block entropy via [`seed_dict_entropy`].
/// `max_window_size` (when set) rejects frames whose window size exceeds the byte cap.
pub(crate) fn decompress_frame_with_dict<C: CancelCheck + Copy>(
    input: DecompressInput<'_, C>,
    workspace: &mut DecompressWorkspace,
) -> Result<usize, Error> {
    let DecompressInput {
        data,
        out,
        expected_dict_id,
        dict,
        max_window_size,
        magicbytes,
        max_block_size,
        cancel,
    } = input;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (header, rest) = parse_frame_start(data, magicbytes)?;
    check_max_window_size(&header, max_window_size)?;
    if let Some(id) = header.dict_id
        && expected_dict_id.is_some_and(|e| e != id)
    {
        return Err(Error::InvalidHeader);
    }
    let mut last: Option<RepeatTables> = None;
    seed_dict_entropy(dict, workspace, &mut last)?;
    let start = out.len();
    if let Some(size) = header.content_size {
        // Cheap fail-fast: the declared content size can never be smaller than the
        // literals produced by the block structure (match expansion can only add bytes).
        let literals_sum = regenerated_size_sum(rest, &header)?;
        if literals_sum > size {
            return Err(Error::InvalidHeader);
        }
    }
    let prefix: &[u8] = match dict {
        Some(d) => dict_prefix(d),
        None => &[],
    };
    let prefix_len = prefix.len();
    // Reuse the workspace window instead of allocating a fresh copy per
    // frame; `clear` retains capacity and the explicit reset here makes
    // the reuse safe for direct callers that did not clear first.
    workspace.window.clear();
    workspace.window.extend_from_slice(prefix);
    let block_cap = effective_block_cap(&header, max_block_size);
    let rest_after = walk_frame_body(&header, rest, |block, consumed, r| {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let base = workspace.window.len();
        match block.kind {
            BlockKind::Raw => workspace.window.extend_from_slice(&r[..consumed]),
            BlockKind::Rle => {
                let Some(&byte) = r.first() else {
                    return Err(Error::InvalidBlock);
                };
                workspace
                    .window
                    .extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                decode_compressed_block(r, consumed, &header, workspace, &mut last)?;
            }
        }
        // Decoded-size cap (like `IncrementalDecoder::check_block_decoded`):
        // the block's regenerated size must not exceed the effective cap.
        if (workspace.window.len() - base) as u64 > block_cap {
            return Err(Error::InvalidBlock);
        }
        Ok(())
    })?;
    out.extend_from_slice(&workspace.window[prefix_len..]);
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
    max_window_size: Option<u64>,
    magicbytes: Option<bool>,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut workspace = DecompressWorkspace::new();
    decompress_all_with_dict_into_workspace(
        DecoderPipeline {
            data,
            single_frame,
            dict,
            max_window_size,
            magicbytes,
            max_block_size: 0,
            cancel,
        },
        &mut workspace,
        &mut out,
    )?;
    Ok(out)
}

/// Everything needed to drive the frame walk: frame bytes, single-frame flag,
/// dictionary, window bound, magic expectation and cancellation token.
#[derive(Clone, Copy)]
pub(crate) struct DecoderPipeline<'a, C> {
    pub data: &'a [u8],
    pub single_frame: bool,
    pub dict: Option<&'a DictState<'a>>,
    pub max_window_size: Option<u64>,
    pub magicbytes: Option<bool>,
    pub max_block_size: u32,
    pub cancel: C,
}

/// Same as [`decompress_all_with_dict`], but the caller owns the workspace and
/// output buffer (reused across frames/calls) and they are cleared here.
pub(crate) fn decompress_all_with_dict_into_workspace<C: CancelCheck + Copy>(
    pipeline: DecoderPipeline<'_, C>,
    workspace: &mut DecompressWorkspace,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let DecoderPipeline {
        data,
        single_frame,
        dict,
        max_window_size,
        magicbytes,
        max_block_size,
        cancel,
    } = pipeline;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if data.is_empty() {
        return Err(Error::InvalidHeader);
    }
    workspace.clear();
    out.clear();
    let mut rest = data;
    while !rest.is_empty() {
        if let Some(r) = skip_skippable(rest)? {
            rest = r;
            continue;
        }
        workspace.clear();
        let frame_len = match dict {
            None => decompress_frame_with_dict(
                DecompressInput {
                    data: rest,
                    out,
                    expected_dict_id: None,
                    dict: None,
                    max_window_size,
                    magicbytes,
                    max_block_size,
                    cancel,
                },
                workspace,
            )?,
            Some(d) => {
                let expected_dict_id = match d {
                    DictState::Prepared(p) if p.full_magic() => NonZeroU32::new(p.dict_id()),
                    DictState::DecoderPrepared(p) if p.full_magic() => NonZeroU32::new(p.dict_id()),
                    _ => None,
                };
                decompress_frame_with_dict(
                    DecompressInput {
                        data: rest,
                        out,
                        expected_dict_id,
                        dict: Some(d),
                        max_window_size,
                        magicbytes,
                        max_block_size,
                        cancel,
                    },
                    workspace,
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
    Ok(())
}

/// C `ZSTD_CONTENTSIZE_ERROR` (`u64::MAX - 1`): reserved sentinel, so the
/// largest representable bound is `CONTENTSIZE_ERROR - 1`.
const CONTENTSIZE_ERROR: u64 = u64::MAX - 1;

/// Exact total decompressed size if every frame in `data` records its content
/// size (via the header FCS field); otherwise `None`. Skippable frames are
/// stepped over without affecting the total. A recorded size at or above
/// `CONTENTSIZE_ERROR`, or a total at or above it, is `None` (C
/// `decompressBound` returns `CONTENTSIZE_ERROR`).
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
        if content_size >= CONTENTSIZE_ERROR {
            return None;
        }
        let r = walk_frame_body(&header, header_rest, |_, _, _| Ok(())).ok()?;
        total = total.checked_add(content_size)?;
        if total >= CONTENTSIZE_ERROR {
            return None;
        }
        let mut len = rest.len() - r.len();
        if header.checksum {
            if r.len() < 4 {
                return None;
            }
            len += 4;
        }
        // r is a suffix of header_rest, itself a suffix of rest, so
        // len <= rest.len(); the checksum guard bounds the + 4.
        rest = &rest[len..];
    }
    Some(total)
}

/// Best-effort estimate of the decompressed size.
///
/// Each frame contributes its recorded content size when it records one,
/// otherwise the sum of its block regenerated sizes (raw block size, RLE
/// size, or literals regenerated size for compressed blocks). A recorded
/// size at or above `CONTENTSIZE_ERROR`, or a total at or above it, is
/// `None` (C `decompressBound` returns `CONTENTSIZE_ERROR`). Note that for
/// compressed blocks without a recorded size the regenerated size is the
/// literals count before sequences expand the output, so this is not a
/// guaranteed upper bound — clients must not rely on it for sizing without
/// a recorded content size.
pub(crate) fn upper_bound(data: &[u8], magicbytes: Option<bool>) -> Option<usize> {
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
        let (frame_total, r) = match header.content_size {
            Some(content_size) => {
                if content_size >= CONTENTSIZE_ERROR {
                    return None;
                }
                let r = walk_frame_body(&header, header_rest, |_, _, _| Ok(())).ok()?;
                (content_size, r)
            }
            None => {
                let mut frame_total = 0u64;
                let r = walk_frame_body(&header, header_rest, |block, _consumed, r| {
                    frame_total = frame_total
                        .checked_add(regenerated_size(block, r)?)
                        .ok_or(Error::InvalidBlock)?;
                    Ok(())
                })
                .ok()?;
                (frame_total, r)
            }
        };
        total = total.checked_add(frame_total)?;
        if total >= CONTENTSIZE_ERROR {
            return None;
        }
        let mut len = rest.len() - r.len();
        if header.checksum {
            if r.len() < 4 {
                return None;
            }
            len += 4;
        }
        // r is a suffix of header_rest, itself a suffix of rest, so
        // len <= rest.len(); the checksum guard bounds the + 4.
        rest = &rest[len..];
    }
    usize::try_from(total).ok()
}

#[cfg(test)]
mod tests;
