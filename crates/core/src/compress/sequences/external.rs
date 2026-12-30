//! External-sequence ingress (B.4.2): `ExternalSequence`, block summary,
//! conversion, validation, and internal `compress_sequences` /
//! `compress_sequences_and_literals`. Internal only: no public API.
//!
//! Block bodies go through `encode_literals_body` (literals + sequences),
//! which reuses `encode_sequences_section` / `build_sequences_statistics`.

use super::{
    CompressSeq, FseEntropy, LongLengthType, RepeatMode, SeqStore, demote_offcode_repeat_mode,
    update_rep,
};
use crate::common::RepHistory;
use crate::compress::block::{
    EncodeBodyCtx, PrevHufTable, block_header_bytes, encode_literals_body, max_block_size, min_gain,
};
use crate::compress::consts::BLOCKSIZE_MAX;
use crate::compress::params::CParams;
use crate::error::Error;
use crate::format::checksum::checksum;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::workspace::{EntropyScratch, SequenceScratch};
use std::hint::select_unpredictable;

const MIN_CBLOCK_SIZE: usize = 2;
const SMALL_BLOCK_THRESHOLD: usize = MIN_CBLOCK_SIZE + 3 + 1 + 1;

const fn invalid(msg: &'static str) -> Error {
    Error::InvalidArgument(msg)
}

/// A sequence supplied by an external producer (C `ZSTD_Sequence` field
/// order). `rep` is ignored, as in the C conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalSequence {
    /// Back-reference offset.
    pub offset: u32,
    /// Number of literal bytes before the match.
    pub lit_length: u32,
    /// Match length; `0` marks a block delimiter.
    pub match_length: u32,
    /// Repcode hint, ignored during conversion.
    pub rep: u32,
}

/// One block delimited by an external sequence terminator (C `BlockSummary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSummary {
    /// Number of sequences in the block, including the delimiter.
    pub nb_sequences: usize,
    /// Total decompressed bytes in the block.
    pub block_size: usize,
    /// Total literal bytes in the block.
    pub lit_size: usize,
}

/// Sequence-processing flags for external-sequence compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceFlags {
    /// Whether sequences are delimited by explicit terminators.
    pub explicit_delimiters: bool,
    /// Whether sequences are validated before conversion.
    pub validate_sequences: bool,
    /// `searchForExternalRepcodes` resolved (true = enable).
    pub repcode_resolution: bool,
}

/// Options for the internal external-sequence entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalCompressParams {
    /// Resolved compression parameters.
    pub params: CParams,
    /// Raw `maxBlockSize` config value; 0 selects the default.
    pub block_size_max: usize,
    /// Sequence-processing flags.
    pub sequence_flags: SequenceFlags,
    /// Dictionary size used for offset validation.
    pub dict_size: usize,
    /// Whether the frame carries a content checksum.
    pub checksum: bool,
}

/// Mirrors C `ZSTD_validateSequence`: `externalSequences_invalid` maps to
///
/// `InvalidArgument`, the offset bound is `windowSize` once `posInSrc`
/// exceeds it, and the minimum match is 3 when `minMatch == 3` or a
/// sequence producer is registered, otherwise 4.
/// # Errors
///
/// Returns `Error::InvalidArgument` when the offset is too large or the match is too small.
pub fn validate_sequence(
    off_base: u32,
    match_length: u32,
    min_match: u32,
    pos_in_src: usize,
    window_log: u32,
    dict_size: usize,
    use_sequence_producer: bool,
) -> Result<(), Error> {
    let window_size = 1u64 << window_log;
    let offset_bound = if (pos_in_src as u64) > window_size {
        window_size
    } else {
        (pos_in_src as u64) + (dict_size as u64)
    };
    if u64::from(off_base) > offset_bound + u64::from(RepHistory::LEN) {
        return Err(invalid("external sequences invalid: offset too large"));
    }
    let lower_bound = if min_match == 3 || use_sequence_producer {
        3
    } else {
        4
    };
    if match_length < lower_bound {
        return Err(invalid(
            "external sequences invalid: match length too small",
        ));
    }
    Ok(())
}

/// Mirrors C `ZSTD_finalizeOffBase` (repcode IDs are the offBase values
/// 1..=3, plain offsets are `offset + REP_START_LEN`).
pub(crate) fn finalize_off_base(raw_offset: u32, rep: RepHistory, ll0: bool) -> u32 {
    let c1 = select_unpredictable(ll0, rep.arr[1], rep.arr[0]);
    let c2 = select_unpredictable(ll0, rep.arr[2], rep.arr[1]);
    let c3 = select_unpredictable(ll0, rep.arr[0].wrapping_sub(1), rep.arr[2]);

    let off_base = raw_offset.wrapping_add(RepHistory::LEN);
    let off_base = select_unpredictable(raw_offset == c3, 3, off_base);
    let off_base = select_unpredictable(raw_offset == c2, 2, off_base);
    select_unpredictable(raw_offset == c1, 1, off_base)
}

fn finalize_off_base_then_update(raw_offset: u32, rep: &mut RepHistory, ll0: bool) -> u32 {
    let off_base = finalize_off_base(raw_offset, *rep, ll0);
    update_rep(rep, off_base, ll0);
    off_base
}

/// Shared conversion of a run of non-delimiter sequences into a `SeqStore`.
///
/// `SeqConvertStrictness::Strict` applies the C `convertSequences_noRepcodes`
/// rules (minimum match and single long length); `stop_on_delimiter` is set
/// only by `transfer_w_block_delim`. The `per_seq` hook runs after `off_base`
/// is computed and before the sequence is pushed (validation, `max_nb_seq`,
/// and literal extraction in `transfer_w_block_delim`). Returns
/// `(consumed, long_len)`.
fn convert_seqs<F>(
    store: &mut SeqStore,
    seqs: &[ExternalSequence],
    rep: &mut RepHistory,
    opts: &SeqConvertOpts,
    per_seq: &mut F,
) -> Result<(usize, usize), Error>
where
    F: FnMut(&ExternalSequence, u32, usize) -> Result<(), Error>,
{
    store.clear_keep_capacity();
    let strict = matches!(opts.strict, SeqConvertStrictness::Strict);
    let mut long_len = 0usize;
    let mut consumed = 0usize;
    for (n, seq) in seqs.iter().enumerate() {
        if opts.stop_on_delimiter && seq.match_length == 0 && seq.offset == 0 {
            break;
        }
        if strict && seq.match_length < 3 {
            return Err(invalid(
                "external sequences invalid: match length too small",
            ));
        }
        let off_base = if opts.repcode_resolution {
            finalize_off_base_then_update(seq.offset, rep, seq.lit_length == 0)
        } else {
            seq.offset
                .checked_add(RepHistory::LEN)
                .ok_or_else(|| invalid("external sequences invalid: offset too large"))?
        };
        per_seq(seq, off_base, n)?;
        store.sequences.push(CompressSeq {
            literals_length: seq.lit_length,
            off_base,
            match_length: seq.match_length,
        });
        if strict {
            if seq.match_length > 65_535 + 3 {
                if long_len != 0 {
                    return Err(invalid("external sequences invalid: multiple long lengths"));
                }
                long_len = n + 1;
                store.long_length_type = LongLengthType::MatchLength;
                store.long_length_pos = n;
            }
            if seq.lit_length > 65_535 {
                if long_len != 0 {
                    return Err(invalid("external sequences invalid: multiple long lengths"));
                }
                long_len = n + seqs.len() + 1;
                store.long_length_type = LongLengthType::LiteralLength;
                store.long_length_pos = n;
            }
        }
        consumed = n + 1;
    }
    Ok((consumed, long_len))
}

/// Rebuilds the rep history from the raw offsets of the consumed
/// sequences (oldest first): `RepHistory::put` shifts the previous two
/// entries, preserving them when fewer than three sequences were consumed.
fn rebuild_rep_no_repcodes(rep: &mut RepHistory, consumed: &[ExternalSequence]) {
    for seq in consumed {
        rep.put(seq.offset);
    }
}

enum SeqConvertStrictness {
    /// No minimum-match or long-length checks.
    Plain,
    /// Minimum-match check and single long-length tracking.
    Strict,
}

struct SeqConvertOpts {
    repcode_resolution: bool,
    strict: SeqConvertStrictness,
    stop_on_delimiter: bool,
}

/// Mirrors the scalar C `convertSequences_noRepcodes`: `offBase =
/// offset + REP_START_LEN`, at most one long length (`litLength > 65535`
/// or `matchLength > 65535 + MINMATCH`).
///
/// Returns the C encoding of the
/// long length: `n + 1` for a match, `n + nbSequences + 1` for a
/// literal, `0` when there is none; the store's `long_length_*` fields
/// are set for the single long length.
/// # Errors
///
/// Returns `Error::InvalidArgument` when a match is too small, an offset is too large, or more than one long length occurs.
pub fn convert_sequences_no_repcodes(
    dst: &mut SeqStore,
    in_seqs: &[ExternalSequence],
) -> Result<usize, Error> {
    let mut rep = RepHistory::new();
    let mut noop = |_: &ExternalSequence, _: u32, _: usize| Ok(());
    let opts = SeqConvertOpts {
        repcode_resolution: false,
        strict: SeqConvertStrictness::Strict,
        stop_on_delimiter: false,
    };
    let (_, long_len) = convert_seqs(dst, in_seqs, &mut rep, &opts, &mut noop)?;
    Ok(long_len)
}

/// Mirrors C `ZSTD_get1BlockSummary`: scans to the first
/// `match_length == 0` sequence (its `offset` must be 0); no terminator
/// is `externalSequences_invalid`.
/// # Errors
///
/// Returns `Error::InvalidArgument` when the block has no delimiter, the delimiter offset is non-zero, or the block is too large.
pub fn get1_block_summary(seqs: &[ExternalSequence]) -> Result<BlockSummary, Error> {
    let mut lit_size = 0usize;
    let mut match_size = 0usize;
    for (i, seq) in seqs.iter().enumerate() {
        lit_size = lit_size
            .checked_add(seq.lit_length as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        match_size = match_size
            .checked_add(seq.match_length as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        if seq.match_length == 0 {
            if seq.offset != 0 {
                return Err(invalid(
                    "external sequences invalid: delimiter offset must be 0",
                ));
            }
            return Ok(BlockSummary {
                nb_sequences: i + 1,
                block_size: lit_size + match_size,
                lit_size,
            });
        }
    }
    Err(invalid("external sequences invalid: no block delimiter"))
}

/// Mirrors C `ZSTD_convertBlockSequences`: the last sequence must be a
///
/// delimiter, `nbSequences < max_nb_seq` is required, and the repcode
/// path finalizes offsets with `update_rep` while the no-repcode path
/// rebuilds the rep history from the last three raw offsets.
/// Returns the next rep history.
/// # Errors
///
/// Returns `Error::InvalidArgument` when the block is empty, has too many sequences, or does not end with a delimiter.
pub fn convert_block_sequences(
    store: &mut SeqStore,
    in_seqs: &[ExternalSequence],
    mut rep: RepHistory,
    repcode_resolution: bool,
    max_nb_seq: usize,
) -> Result<RepHistory, Error> {
    if in_seqs.is_empty() {
        return Err(invalid("external sequences invalid: empty block"));
    }
    if in_seqs.len() >= max_nb_seq {
        return Err(invalid(
            "external sequences invalid: not enough memory allocated",
        ));
    }
    let last = in_seqs[in_seqs.len() - 1];
    if last.match_length != 0 || last.offset != 0 {
        return Err(invalid(
            "external sequences invalid: last sequence is not a block delimiter",
        ));
    }
    let mut noop = |_: &ExternalSequence, _: u32, _: usize| Ok(());
    let body = &in_seqs[..in_seqs.len() - 1];
    let opts = SeqConvertOpts {
        repcode_resolution,
        strict: if repcode_resolution {
            SeqConvertStrictness::Plain
        } else {
            SeqConvertStrictness::Strict
        },
        stop_on_delimiter: false,
    };
    convert_seqs(store, body, &mut rep, &opts, &mut noop)?;
    if !repcode_resolution {
        rebuild_rep_no_repcodes(&mut rep, body);
    }
    Ok(rep)
}

#[derive(Debug, Clone, Copy)]
struct SeqPosition {
    idx: usize,
    pos_in_src: usize,
    pos_in_sequence: u64,
}

struct TransferParams {
    validate: bool,
    repcode_resolution: bool,
    min_match: u32,
    window_log: u32,
    dict_size: usize,
    max_nb_seq: usize,
}

#[derive(Debug)]
struct TransferResult {
    consumed: usize,
    next_rep: RepHistory,
    store: SeqStore,
    literals: Vec<u8>,
    position: SeqPosition,
}

fn store_literals(
    literals: &mut Vec<u8>,
    block: &[u8],
    pos: usize,
    len: usize,
) -> Result<(), Error> {
    let Some(bytes) = block.get(pos..pos + len) else {
        return Err(invalid("external sequences invalid: block size mismatch"));
    };
    literals.extend_from_slice(bytes);
    Ok(())
}

fn transfer_w_block_delim(
    seqs: &[ExternalSequence],
    block: &[u8],
    block_size: usize,
    start: SeqPosition,
    prev_rep: RepHistory,
    params: &TransferParams,
) -> Result<TransferResult, Error> {
    let mut store = SeqStore::new();
    let mut literals = Vec::new();
    let mut rep = prev_rep;
    let mut ip = 0usize;
    let mut pos_in_src = start.pos_in_src;
    let start_idx = start.idx;
    let mut per_seq = |seq: &ExternalSequence, off_base: u32, n: usize| -> Result<(), Error> {
        if params.validate {
            pos_in_src = pos_in_src
                .checked_add((seq.lit_length + seq.match_length) as usize)
                .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
            validate_sequence(
                off_base,
                seq.match_length,
                params.min_match,
                pos_in_src,
                params.window_log,
                params.dict_size,
                false,
            )?;
        }
        if n >= params.max_nb_seq {
            return Err(invalid(
                "external sequences invalid: not enough memory allocated",
            ));
        }
        store_literals(&mut literals, block, ip, seq.lit_length as usize)?;
        ip = ip
            .checked_add((seq.lit_length + seq.match_length) as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        Ok(())
    };
    let opts = SeqConvertOpts {
        repcode_resolution: params.repcode_resolution,
        strict: SeqConvertStrictness::Plain,
        stop_on_delimiter: true,
    };
    let (consumed, _) = convert_seqs(
        &mut store,
        &seqs[start_idx..],
        &mut rep,
        &opts,
        &mut per_seq,
    )?;
    let idx = start_idx + consumed;
    if idx == seqs.len() {
        return Err(invalid("external sequences invalid: no block delimiter"));
    }
    if !params.repcode_resolution {
        rebuild_rep_no_repcodes(&mut rep, &seqs[start_idx..idx]);
    }
    let delimiter = seqs[idx];
    if delimiter.lit_length != 0 {
        store_literals(&mut literals, block, ip, delimiter.lit_length as usize)?;
        ip = ip
            .checked_add(delimiter.lit_length as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        pos_in_src = pos_in_src
            .checked_add(delimiter.lit_length as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
    }
    if ip != block_size {
        return Err(invalid("external sequences invalid: block size mismatch"));
    }
    Ok(TransferResult {
        consumed: block_size,
        next_rep: rep,
        store,
        literals,
        position: SeqPosition {
            idx: idx + 1,
            pos_in_src,
            pos_in_sequence: 0,
        },
    })
}

fn adjust_no_delim_sequence(
    curr: ExternalSequence,
    block_size: usize,
    min_match: u32,
    start_pos: &mut u64,
    end_pos: &mut u64,
    bytes_adjustment: &mut u32,
    final_match_split: &mut bool,
) -> Result<Option<(u32, u32)>, Error> {
    let mut lit_length = curr.lit_length;
    let mut match_length = curr.match_length;
    let sequence_length = u64::from(lit_length) + u64::from(match_length);
    if *end_pos >= sequence_length {
        if *start_pos >= u64::from(lit_length) {
            *start_pos -= u64::from(lit_length);
            lit_length = 0;
            match_length -= u32::try_from(*start_pos)
                .map_err(|_| invalid("external sequences invalid: block too large"))?;
        } else {
            lit_length -= u32::try_from(*start_pos)
                .map_err(|_| invalid("external sequences invalid: block too large"))?;
        }
        *end_pos -= sequence_length;
        *start_pos = 0;
        return Ok(Some((lit_length, match_length)));
    }
    if *end_pos > u64::from(lit_length) {
        let adjusted_lit = if *start_pos >= u64::from(lit_length) {
            0
        } else {
            lit_length
                - u32::try_from(*start_pos)
                    .map_err(|_| invalid("external sequences invalid: block too large"))?
        };
        let first_half = u32::try_from(*end_pos - *start_pos)
            .map_err(|_| invalid("external sequences invalid: block too large"))?
            - adjusted_lit;
        if match_length
            > u32::try_from(block_size)
                .map_err(|_| invalid("external sequences invalid: block too large"))?
            && first_half >= min_match
        {
            let second_half = u32::try_from(sequence_length - *end_pos)
                .map_err(|_| invalid("external sequences invalid: block too large"))?;
            let mut first_half = first_half;
            if second_half < min_match {
                let adjustment = min_match - second_half;
                *end_pos -= u64::from(adjustment);
                *bytes_adjustment = adjustment;
                first_half -= adjustment;
            }
            *final_match_split = true;
            return Ok(Some((adjusted_lit, first_half)));
        }
        *bytes_adjustment = u32::try_from(*end_pos - u64::from(curr.lit_length))
            .map_err(|_| invalid("external sequences invalid: block too large"))?;
        *end_pos = u64::from(curr.lit_length);
        return Ok(None);
    }
    Ok(None)
}

fn transfer_no_delim(
    seqs: &[ExternalSequence],
    block: &[u8],
    block_size: usize,
    start: SeqPosition,
    prev_rep: RepHistory,
    params: &TransferParams,
) -> Result<TransferResult, Error> {
    let mut store = SeqStore::new();
    let mut literals = Vec::new();
    let mut rep = prev_rep;
    let mut ip = 0usize;
    let mut pos_in_src = start.pos_in_src;
    let start_idx = start.idx;
    let mut idx = start.idx;
    let mut start_pos = start.pos_in_sequence;
    let mut end_pos = start.pos_in_sequence + block_size as u64;
    let mut bytes_adjustment = 0u32;
    let mut final_match_split = false;
    while end_pos != 0 && idx < seqs.len() && !final_match_split {
        let curr = seqs[idx];
        let Some((lit_length, match_length)) = adjust_no_delim_sequence(
            curr,
            block_size,
            params.min_match,
            &mut start_pos,
            &mut end_pos,
            &mut bytes_adjustment,
            &mut final_match_split,
        )?
        else {
            break;
        };
        let off_base = finalize_off_base_then_update(curr.offset, &mut rep, lit_length == 0);
        if params.validate {
            pos_in_src = pos_in_src
                .checked_add((lit_length + match_length) as usize)
                .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
            validate_sequence(
                off_base,
                match_length,
                params.min_match,
                pos_in_src,
                params.window_log,
                params.dict_size,
                false,
            )?;
        }
        if idx - start_idx >= params.max_nb_seq {
            return Err(invalid(
                "external sequences invalid: not enough memory allocated",
            ));
        }
        store_literals(&mut literals, block, ip, lit_length as usize)?;
        store.sequences.push(CompressSeq {
            literals_length: lit_length,
            off_base,
            match_length,
        });
        ip = ip
            .checked_add((lit_length + match_length) as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        if !final_match_split {
            idx += 1;
        }
    }
    let iend = block_size
        .checked_sub(bytes_adjustment as usize)
        .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
    if ip != iend {
        let last_ll = iend - ip;
        store_literals(&mut literals, block, ip, last_ll)?;
        pos_in_src = pos_in_src
            .checked_add(last_ll)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
    }
    Ok(TransferResult {
        consumed: iend,
        next_rep: rep,
        store,
        literals,
        position: SeqPosition {
            idx,
            pos_in_src,
            pos_in_sequence: end_pos,
        },
    })
}

fn block_size_explicit_delimiter(
    seqs: &[ExternalSequence],
    start_idx: usize,
) -> Result<usize, Error> {
    let mut block_size = 0usize;
    let mut spos = start_idx;
    while spos < seqs.len() {
        let end = seqs[spos].offset == 0;
        block_size = block_size
            .checked_add((seqs[spos].lit_length + seqs[spos].match_length) as usize)
            .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
        if block_size > BLOCKSIZE_MAX as usize {
            return Err(invalid("external sequences invalid: block too large"));
        }
        if end {
            if seqs[spos].match_length != 0 {
                return Err(invalid(
                    "external sequences invalid: delimiter format error",
                ));
            }
            return Ok(block_size);
        }
        spos += 1;
    }
    Err(invalid("external sequences invalid: no block delimiter"))
}

fn determine_block_size(
    explicit_delimiters: bool,
    block_size_target: usize,
    remaining: usize,
    seqs: &[ExternalSequence],
    start_idx: usize,
) -> Result<usize, Error> {
    if !explicit_delimiters {
        return Ok(remaining.min(block_size_target));
    }
    let explicit = block_size_explicit_delimiter(seqs, start_idx)?;
    if explicit > block_size_target || explicit > remaining {
        return Err(invalid("external sequences invalid: block too large"));
    }
    Ok(explicit)
}

const fn max_nb_seq(block_size_max: usize, min_match: u32) -> usize {
    let divider = if min_match == 3 { 3 } else { 4 };
    block_size_max / divider
}

const fn frame_header(params: &CParams, content_size: usize, checksum: bool) -> FrameHeader {
    let window_size = 1u64 << params.window_log.get();
    let single_segment = window_size >= (content_size as u64);
    FrameHeader {
        window_size: if single_segment {
            content_size as u64
        } else {
            window_size
        },
        single_segment,
        checksum,
        content_size: Some(content_size as u64),
        dict_id: None,
    }
}

const FRAME_HEADER_MAX: usize = 18;
const BLOCK_HEADER_SIZE: usize = 3;

fn effective_cap(dst: &[u8], cap: usize) -> usize {
    cap.min(dst.len())
}

fn write_bytes_at(dst: &mut [u8], pos: usize, cap: usize, bytes: &[u8]) -> Result<usize, Error> {
    let remaining = effective_cap(dst, cap).saturating_sub(pos);
    if bytes.len() > remaining {
        return Err(Error::DestinationTooSmall);
    }
    dst[pos..pos + bytes.len()].copy_from_slice(bytes);
    Ok(bytes.len())
}

/// C `ZSTD_writeFrameHeader` checks `dstCapacity < ZSTD_FRAMEHEADERSIZE_MAX`
/// (18) before writing the actual, usually smaller, header.
fn write_frame_header_into(
    dst: &mut [u8],
    cap: usize,
    header: &FrameHeader,
) -> Result<usize, Error> {
    if effective_cap(dst, cap) < FRAME_HEADER_MAX {
        return Err(Error::DestinationTooSmall);
    }
    let mut scratch = Vec::new();
    scratch.extend_from_slice(&MAGIC);
    write_header(header, &mut scratch)?;
    write_bytes_at(dst, 0, cap, &scratch)
}

/// C `ZSTD_noCompressBlock`: `srcSize + blockHeaderSize > dstCapacity`.
fn write_raw_block_into(
    dst: &mut [u8],
    pos: usize,
    cap: usize,
    data: &[u8],
    last_block: bool,
) -> Result<usize, Error> {
    let size = u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?;
    if data.len()
        > effective_cap(dst, cap)
            .saturating_sub(pos)
            .saturating_sub(BLOCK_HEADER_SIZE)
    {
        return Err(Error::DestinationTooSmall);
    }
    let header = block_header_bytes(last_block, 0, size);
    let mut written = write_bytes_at(dst, pos, cap, &header)?;
    written += write_bytes_at(dst, pos + written, cap, data)?;
    Ok(written)
}

/// C `ZSTD_rleCompressBlock`: `dstCapacity < 4` is too small.
fn write_rle_block_into(
    dst: &mut [u8],
    pos: usize,
    cap: usize,
    byte: u8,
    count: u32,
    last_block: bool,
) -> Result<usize, Error> {
    if effective_cap(dst, cap).saturating_sub(pos) < 4 {
        return Err(Error::DestinationTooSmall);
    }
    let header = block_header_bytes(last_block, 1, count);
    let mut written = write_bytes_at(dst, pos, cap, &header)?;
    written += write_bytes_at(dst, pos + written, cap, &[byte])?;
    Ok(written)
}

fn write_block_header_into(
    dst: &mut [u8],
    pos: usize,
    cap: usize,
    last_block: bool,
    kind: u8,
    size: u32,
) -> Result<usize, Error> {
    write_bytes_at(dst, pos, cap, &block_header_bytes(last_block, kind, size))
}

fn write_checksum_into(dst: &mut [u8], pos: usize, cap: usize, value: u32) -> Result<usize, Error> {
    if effective_cap(dst, cap).saturating_sub(pos) < 4 {
        return Err(Error::DestinationTooSmall);
    }
    write_bytes_at(dst, pos, cap, &value.to_le_bytes())
}

fn is_rle(data: &[u8]) -> bool {
    !data.is_empty() && data.iter().all(|&b| b == data[0])
}

const fn maybe_rle(nb_seqs: usize, nb_lits: usize) -> bool {
    nb_seqs < 4 && nb_lits < 10
}

struct EntropyOutcome {
    written: usize,
    section: crate::compress::block::EncodedLiteralSection,
}

/// Inputs for one entropy-compressed block: destination slice and body
/// capacity, the converted sequences and literals, compression params,
/// previous entropy state, and the reusable scratch buffers.
struct EntropyCompressInput<'a> {
    dst: &'a mut [u8],
    pos: usize,
    cap: usize,
    store: &'a SeqStore,
    literals: &'a [u8],
    params: &'a ExternalCompressParams,
    prev_huf: Option<&'a PrevHufTable>,
    prev_fse: &'a FseEntropy,
    entropy: &'a mut EntropyScratch,
    seq_scratch: &'a mut SequenceScratch,
    max_block_size: usize,
}

fn entropy_compress_block(input: EntropyCompressInput<'_>) -> Result<EntropyOutcome, Error> {
    let EntropyCompressInput {
        dst,
        pos,
        cap,
        store,
        literals,
        params,
        prev_huf,
        prev_fse,
        entropy,
        seq_scratch,
        max_block_size,
    } = input;
    // `encode_literals_body` is a shared Vec-based path; its result is
    // checked against the body capacity before copying into `dst`, so
    // `dst` is never written past `cap`.
    let mut body = Vec::new();
    let ctx = EncodeBodyCtx {
        params: params.params,
        prev_huf,
        prev_fse,
        max_block_size,
        entropy,
        sequences: seq_scratch,
    };
    let section = encode_literals_body(literals, &store.sequences, &mut body, ctx)?;
    if body.len() > cap {
        return Err(Error::DestinationTooSmall);
    }
    let written = write_bytes_at(dst, pos, cap.saturating_add(pos), &body)?;
    Ok(EntropyOutcome { written, section })
}

fn confirm_entropy(
    prev_huf: &mut Option<PrevHufTable>,
    prev_fse: &mut FseEntropy,
    section: &crate::compress::block::EncodedLiteralSection,
) {
    if let Some(table) = &section.fresh_table {
        *prev_huf = Some(PrevHufTable {
            table: table.clone(),
            repeat_mode: RepeatMode::Check,
        });
    }
    if let Some(next) = &section.next_fse {
        *prev_fse = next.clone();
        demote_offcode_repeat_mode(prev_fse);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockMode {
    Fallback,
    Strict,
}

struct BlockWork<'a> {
    store: SeqStore,
    literals: Vec<u8>,
    block: Option<&'a [u8]>,
    block_size: usize,
    last_block: bool,
    next_rep: RepHistory,
}

struct BlockLoopState {
    entropy: EntropyScratch,
    seq_scratch: SequenceScratch,
    prev_huf: Option<PrevHufTable>,
    prev_fse: FseEntropy,
    prev_rep: RepHistory,
    first_block: bool,
}

fn fallback_compressed_size(
    first_block: bool,
    nb_seq: usize,
    literals_len: usize,
    block: &[u8],
    outcome: &EntropyOutcome,
    max_compressed: usize,
) -> usize {
    if !first_block && maybe_rle(nb_seq, literals_len) && is_rle(block) {
        1
    } else if outcome.section.declined || outcome.section.size >= max_compressed {
        0
    } else {
        outcome.section.size
    }
}

struct EntropyRunInput<'d, 'o, 's, 't> {
    dst: &'d mut [u8],
    pos: usize,
    cap: usize,
    options: &'o ExternalCompressParams,
    block_size_max: usize,
    mode: BlockMode,
    state: &'s mut BlockLoopState,
    store: &'t SeqStore,
    literals: &'t [u8],
}

fn run_entropy_block(
    input: EntropyRunInput<'_, '_, '_, '_>,
) -> Result<(usize, Result<EntropyOutcome, Error>), Error> {
    let EntropyRunInput {
        dst,
        pos,
        cap,
        options,
        block_size_max,
        mode,
        state,
        store,
        literals,
    } = input;
    if effective_cap(dst, cap).saturating_sub(pos) < BLOCK_HEADER_SIZE {
        return Err(Error::DestinationTooSmall);
    }
    let body_cap = effective_cap(dst, cap) - pos - BLOCK_HEADER_SIZE;
    let max_block_size = if mode == BlockMode::Strict {
        usize::MAX
    } else {
        block_size_max
    };
    let entropy_result = entropy_compress_block(EntropyCompressInput {
        dst: &mut *dst,
        pos: pos + BLOCK_HEADER_SIZE,
        cap: body_cap,
        store,
        literals,
        params: options,
        prev_huf: state.prev_huf.as_ref(),
        prev_fse: &state.prev_fse,
        entropy: &mut state.entropy,
        seq_scratch: &mut state.seq_scratch,
        max_block_size,
    });
    Ok((body_cap, entropy_result))
}

struct EmitBlockInput<'d, 'o, 's, 'w> {
    dst: &'d mut [u8],
    pos: usize,
    cap: usize,
    options: &'o ExternalCompressParams,
    block_size_max: usize,
    mode: BlockMode,
    state: &'s mut BlockLoopState,
    work: BlockWork<'w>,
}

struct StrictBlockInput<'d, 's> {
    dst: &'d mut [u8],
    pos: usize,
    cap: usize,
    block_size_max: usize,
    state: &'s mut BlockLoopState,
    last_block: bool,
    next_rep: RepHistory,
}

fn write_strict_block(
    input: StrictBlockInput<'_, '_>,
    entropy_result: Result<EntropyOutcome, Error>,
) -> Result<usize, Error> {
    let StrictBlockInput {
        dst,
        pos,
        cap,
        block_size_max,
        state,
        last_block,
        next_rep,
    } = input;
    let outcome = entropy_result?;
    if outcome.section.declined
        || outcome.section.size > block_size_max
        || outcome.section.size <= 1
    {
        return Err(invalid(
            "external sequences invalid: cannot produce uncompressed block",
        ));
    }
    confirm_entropy(&mut state.prev_huf, &mut state.prev_fse, &outcome.section);
    state.prev_rep = next_rep;
    let written = write_block_header_into(
        dst,
        pos,
        cap,
        last_block,
        2,
        u32::try_from(outcome.section.size).map_err(|_| Error::InvalidBlock)?,
    )?;
    Ok(written + outcome.written)
}

fn emit_block(input: EmitBlockInput<'_, '_, '_, '_>) -> Result<usize, Error> {
    let EmitBlockInput {
        dst,
        pos,
        cap,
        options,
        block_size_max,
        mode,
        state,
        work,
    } = input;
    let last_block = work.last_block;
    let BlockWork {
        store,
        literals,
        block,
        block_size,
        next_rep,
        ..
    } = work;
    if mode == BlockMode::Fallback && block_size < SMALL_BLOCK_THRESHOLD {
        let Some(block_bytes) = block else {
            unreachable!("fallback blocks carry source bytes")
        };
        return write_raw_block_into(dst, pos, cap, block_bytes, last_block);
    }
    let (body_cap, entropy_result) = run_entropy_block(EntropyRunInput {
        dst: &mut *dst,
        pos,
        cap,
        options,
        block_size_max,
        mode,
        state,
        store: &store,
        literals: &literals,
    })?;
    match mode {
        BlockMode::Strict => write_strict_block(
            StrictBlockInput {
                dst: &mut *dst,
                pos,
                cap,
                block_size_max,
                state,
                last_block,
                next_rep,
            },
            entropy_result,
        ),
        BlockMode::Fallback => {
            let Some(block_bytes) = block else {
                unreachable!("fallback blocks carry source bytes")
            };
            let entropy_outcome = match entropy_result {
                Ok(outcome) => Some(outcome),
                Err(Error::DestinationTooSmall) if block_size <= body_cap => None,
                Err(e) => return Err(e),
            };
            let compressed_size = match &entropy_outcome {
                Some(outcome) => fallback_compressed_size(
                    state.first_block,
                    store.nb_seq(),
                    literals.len(),
                    block_bytes,
                    outcome,
                    block_size.saturating_sub(min_gain(block_size, options.params.strategy)),
                ),
                None => 0,
            };
            state.first_block = false;
            let written = if compressed_size == 0 {
                write_raw_block_into(dst, pos, cap, block_bytes, last_block)?
            } else if compressed_size == 1 {
                write_rle_block_into(
                    dst,
                    pos,
                    cap,
                    block_bytes[0],
                    u32::try_from(block_bytes.len()).map_err(|_| Error::InvalidBlock)?,
                    last_block,
                )?
            } else {
                let size = u32::try_from(compressed_size).map_err(|_| Error::InvalidBlock)?;
                write_block_header_into(dst, pos, cap, last_block, 2, size)?;
                let Some(outcome) = entropy_outcome else {
                    unreachable!("compressed_size is non-zero only for a successful entropy result")
                };
                confirm_entropy(&mut state.prev_huf, &mut state.prev_fse, &outcome.section);
                state.prev_rep = next_rep;
                BLOCK_HEADER_SIZE + compressed_size
            };
            Ok(written)
        }
    }
}

struct BlockLoopInput<'d, 'o> {
    dst: &'d mut [u8],
    cap: usize,
    pos: usize,
    options: &'o ExternalCompressParams,
    block_size_max: usize,
    mode: BlockMode,
}

fn write_blocks_into<'a, D, F>(
    input: BlockLoopInput<'_, '_>,
    state: &mut D,
    next_block: &mut F,
) -> Result<usize, Error>
where
    F: FnMut(RepHistory, &mut D) -> Result<Option<BlockWork<'a>>, Error>,
{
    let BlockLoopInput {
        dst,
        cap,
        mut pos,
        options,
        block_size_max,
        mode,
    } = input;
    let mut loop_state = BlockLoopState {
        entropy: EntropyScratch::default(),
        seq_scratch: SequenceScratch::default(),
        prev_huf: None,
        prev_fse: FseEntropy::default(),
        prev_rep: RepHistory::new(),
        first_block: true,
    };
    while let Some(work) = next_block(loop_state.prev_rep, state)? {
        let last_block = work.last_block;
        pos += emit_block(EmitBlockInput {
            dst: &mut *dst,
            pos,
            cap,
            options,
            block_size_max,
            mode,
            state: &mut loop_state,
            work,
        })?;
        if last_block {
            break;
        }
    }
    Ok(pos)
}

struct SeqBlockState {
    position: SeqPosition,
    remaining: usize,
    ip: usize,
}

fn next_seq_block<'a>(
    state: &mut SeqBlockState,
    seqs: &[ExternalSequence],
    src: &'a [u8],
    options: &ExternalCompressParams,
    block_size_max: usize,
    transfer_params: &TransferParams,
    prev_rep: RepHistory,
) -> Result<Option<BlockWork<'a>>, Error> {
    if state.remaining == 0 {
        return Ok(None);
    }
    let block_size_target = determine_block_size(
        options.sequence_flags.explicit_delimiters,
        block_size_max,
        state.remaining,
        seqs,
        state.position.idx,
    )?;
    let last_block = block_size_target == state.remaining;
    let transfer = if options.sequence_flags.explicit_delimiters {
        transfer_w_block_delim(
            seqs,
            &src[state.ip..state.ip + block_size_target],
            block_size_target,
            state.position,
            prev_rep,
            transfer_params,
        )?
    } else {
        transfer_no_delim(
            seqs,
            &src[state.ip..state.ip + block_size_target],
            block_size_target,
            state.position,
            prev_rep,
            transfer_params,
        )?
    };
    let block_size = transfer.consumed;
    state.position = transfer.position;
    let block = &src[state.ip..state.ip + block_size];
    state.ip += block_size;
    state.remaining -= block_size;
    Ok(Some(BlockWork {
        store: transfer.store,
        literals: transfer.literals,
        block: Some(block),
        block_size,
        last_block,
        next_rep: transfer.next_rep,
    }))
}

struct LitBlockState {
    seq_offset: usize,
    lit_offset: usize,
    remaining: usize,
}

fn next_literals_block<'a>(
    state: &mut LitBlockState,
    seqs: &[ExternalSequence],
    literals: &'a [u8],
    options: &ExternalCompressParams,
    block_size_max: usize,
    prev_rep: RepHistory,
) -> Result<Option<BlockWork<'a>>, Error> {
    if state.seq_offset >= seqs.len() {
        return Ok(None);
    }
    let block = get1_block_summary(&seqs[state.seq_offset..])?;
    let last_block = block.nb_sequences == seqs.len() - state.seq_offset;
    if block.lit_size > literals.len() - state.lit_offset {
        return Err(invalid("external sequences invalid: literals discrepancy"));
    }
    if block.block_size > block_size_max {
        return Err(invalid("external sequences invalid: block too large"));
    }
    let mut store = SeqStore::new();
    let next_rep = convert_block_sequences(
        &mut store,
        &seqs[state.seq_offset..state.seq_offset + block.nb_sequences],
        prev_rep,
        options.sequence_flags.repcode_resolution,
        max_nb_seq(block_size_max, options.params.min_match as u32),
    )?;
    state.seq_offset += block.nb_sequences;
    state.remaining = state
        .remaining
        .checked_sub(block.block_size)
        .ok_or_else(|| invalid("external sequences invalid: block too large"))?;
    let block_literals = &literals[state.lit_offset..state.lit_offset + block.lit_size];
    state.lit_offset += block.lit_size;
    Ok(Some(BlockWork {
        store,
        literals: block_literals.to_vec(),
        block: None,
        block_size: block.block_size,
        last_block,
        next_rep,
    }))
}

/// Internal `ZSTD_compressSequences` (no dictionary): explicit or
///
/// non-delimited external sequences over `src`. Small blocks go raw,
/// a non-first block with `maybeRLE` and uniform data goes RLE, and a
/// declined / incompressible entropy block goes raw. Writes into `dst`
/// up to `cap` bytes (C `dstCapacity`) and returns the bytes written.
/// # Errors
///
/// Returns `Error::DestinationTooSmall` when `cap` cannot hold the frame,
/// or `Error` when sequences are invalid, a block is too large, or entropy encoding fails.
pub fn compress_sequences(
    dst: &mut [u8],
    cap: usize,
    seqs: &[ExternalSequence],
    src: &[u8],
    options: ExternalCompressParams,
) -> Result<usize, Error> {
    let params = options.params;
    let config_max = if options.block_size_max == 0 {
        BLOCKSIZE_MAX as usize
    } else {
        options.block_size_max
    };
    let block_size_max = max_block_size(&params, config_max);
    let mut pos = write_frame_header_into(
        dst,
        cap,
        &frame_header(&params, src.len(), options.checksum),
    )?;
    if src.is_empty() {
        // C empty-frame check: `dstCapacity < 4` after the header.
        if effective_cap(dst, cap).saturating_sub(pos) < 4 {
            return Err(Error::DestinationTooSmall);
        }
        pos += write_raw_block_into(dst, pos, cap, &[], true)?;
        if options.checksum {
            pos += write_checksum_into(dst, pos, cap, checksum(src))?;
        }
        return Ok(pos);
    }
    let transfer_params = TransferParams {
        validate: options.sequence_flags.validate_sequences,
        repcode_resolution: options.sequence_flags.repcode_resolution,
        min_match: params.min_match as u32,
        window_log: u32::from(params.window_log.get()),
        dict_size: options.dict_size,
        max_nb_seq: max_nb_seq(block_size_max, params.min_match as u32),
    };
    let mut state = SeqBlockState {
        position: SeqPosition {
            idx: 0,
            pos_in_src: 0,
            pos_in_sequence: 0,
        },
        remaining: src.len(),
        ip: 0,
    };
    pos = write_blocks_into(
        BlockLoopInput {
            dst,
            cap,
            pos,
            options: &options,
            block_size_max,
            mode: BlockMode::Fallback,
        },
        &mut state,
        &mut |prev_rep, state: &mut SeqBlockState| {
            next_seq_block(
                state,
                seqs,
                src,
                &options,
                block_size_max,
                &transfer_params,
                prev_rep,
            )
        },
    )?;
    if options.checksum {
        pos += write_checksum_into(dst, pos, cap, checksum(src))?;
    }
    Ok(pos)
}

/// Internal `ZSTD_compressSequencesAndLiterals`: explicit delimiters,
/// no checksum / validation, and no raw fallback (a declined or
/// oversized block is `InvalidArgument`).
///
/// Writes into `dst` up to `cap` bytes (C `dstCapacity`) and returns
/// the bytes written.
/// # Errors
///
/// Returns `Error::DestinationTooSmall` when `cap` cannot hold the frame,
/// or `Error` when sequences are invalid, a block is too large, or entropy encoding fails.
pub fn compress_sequences_and_literals(
    dst: &mut [u8],
    cap: usize,
    seqs: &[ExternalSequence],
    literals: &[u8],
    decompressed_size: usize,
    options: ExternalCompressParams,
) -> Result<usize, Error> {
    if options.checksum {
        return Err(invalid(
            "external sequences invalid: checksum not supported",
        ));
    }
    if options.sequence_flags.validate_sequences {
        return Err(invalid(
            "external sequences invalid: sequence validation not supported",
        ));
    }
    if !options.sequence_flags.explicit_delimiters {
        return Err(invalid(
            "external sequences invalid: explicit delimiters required",
        ));
    }
    let params = options.params;
    let config_max = if options.block_size_max == 0 {
        BLOCKSIZE_MAX as usize
    } else {
        options.block_size_max
    };
    let block_size_max = max_block_size(&params, config_max);
    let mut pos =
        write_frame_header_into(dst, cap, &frame_header(&params, decompressed_size, false))?;
    // C checks `nbSequences == 0` after the header, before the empty-block case.
    if seqs.is_empty() {
        return Err(invalid("external sequences invalid: empty block"));
    }
    if seqs.len() == 1 && seqs[0].lit_length == 0 {
        // C empty-frame check: `dstCapacity < 3` after the header.
        if effective_cap(dst, cap).saturating_sub(pos) < BLOCK_HEADER_SIZE {
            return Err(Error::DestinationTooSmall);
        }
        pos += write_raw_block_into(dst, pos, cap, &[], true)?;
        return Ok(pos);
    }
    let mut state = LitBlockState {
        seq_offset: 0,
        lit_offset: 0,
        remaining: decompressed_size,
    };
    pos = write_blocks_into(
        BlockLoopInput {
            dst,
            cap,
            pos,
            options: &options,
            block_size_max,
            mode: BlockMode::Strict,
        },
        &mut state,
        &mut |prev_rep, state: &mut LitBlockState| {
            next_literals_block(state, seqs, literals, &options, block_size_max, prev_rep)
        },
    )?;
    if state.lit_offset != literals.len() {
        return Err(invalid(
            "external sequences invalid: literals not entirely consumed",
        ));
    }
    if state.remaining != 0 {
        return Err(invalid(
            "external sequences invalid: sequences do not represent src size",
        ));
    }
    Ok(pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::params::{ParamOverrides, params_for_level_and_size};
    use crate::error::Error;
    use std::assert_matches;

    fn ext(offset: u32, lit_length: u32, match_length: u32) -> ExternalSequence {
        ExternalSequence {
            offset,
            lit_length,
            match_length,
            rep: 0,
        }
    }

    fn params_for(src_len: usize) -> CParams {
        params_for_level_and_size(3, src_len as u64, None, None, 0, ParamOverrides::default())
            .unwrap()
    }

    fn external_params(params: CParams) -> ExternalCompressParams {
        ExternalCompressParams {
            params,
            block_size_max: 0,
            sequence_flags: SequenceFlags {
                explicit_delimiters: true,
                validate_sequences: false,
                repcode_resolution: false,
            },
            dict_size: 0,
            checksum: false,
        }
    }

    fn compress_sequences_vec(
        seqs: &[ExternalSequence],
        src: &[u8],
        options: ExternalCompressParams,
    ) -> Result<Vec<u8>, Error> {
        let cap = crate::compress_bound(src.len())?;
        let mut dst = vec![0u8; cap];
        let written = compress_sequences(&mut dst, cap, seqs, src, options)?;
        dst.truncate(written);
        Ok(dst)
    }

    fn compress_sequences_and_literals_vec(
        seqs: &[ExternalSequence],
        literals: &[u8],
        decompressed_size: usize,
        options: ExternalCompressParams,
    ) -> Result<Vec<u8>, Error> {
        let cap = crate::compress_bound(decompressed_size)?;
        let mut dst = vec![0u8; cap];
        let written = compress_sequences_and_literals(
            &mut dst,
            cap,
            seqs,
            literals,
            decompressed_size,
            options,
        )?;
        dst.truncate(written);
        Ok(dst)
    }

    #[test]
    fn convert_sequences_no_repcodes_multi_sequence_off_base() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(5, 2, 10), ext(1, 0, 3)];
        let long_len = convert_sequences_no_repcodes(&mut store, &seqs).unwrap();
        assert_eq!(long_len, 0);
        assert_eq!(
            store.sequences,
            vec![
                CompressSeq {
                    literals_length: 2,
                    off_base: 8,
                    match_length: 10,
                },
                CompressSeq {
                    literals_length: 0,
                    off_base: 4,
                    match_length: 3,
                },
            ]
        );
        assert_eq!(store.long_length_type, LongLengthType::None);
    }

    #[test]
    fn convert_sequences_no_repcodes_single_long_match() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 0, 65_539)];
        let long_len = convert_sequences_no_repcodes(&mut store, &seqs).unwrap();
        assert_eq!(long_len, 1);
        assert_eq!(store.long_length_type, LongLengthType::MatchLength);
        assert_eq!(store.long_length_pos, 0);
        assert_eq!(store.sequences[0].match_length, 65_539);
    }

    #[test]
    fn convert_sequences_no_repcodes_single_long_literal() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 65_536, 3)];
        let long_len = convert_sequences_no_repcodes(&mut store, &seqs).unwrap();
        assert_eq!(long_len, 2);
        assert_eq!(store.long_length_type, LongLengthType::LiteralLength);
        assert_eq!(store.long_length_pos, 0);
        assert_eq!(store.sequences[0].literals_length, 65_536);
    }

    #[test]
    fn convert_sequences_no_repcodes_long_in_second_sequence() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 0, 3), ext(2, 0, 65_539)];
        let long_len = convert_sequences_no_repcodes(&mut store, &seqs).unwrap();
        assert_eq!(long_len, 2);
        assert_eq!(store.long_length_type, LongLengthType::MatchLength);
        assert_eq!(store.long_length_pos, 1);
    }

    #[test]
    fn convert_sequences_no_repcodes_two_longs_is_error() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 65_536, 3), ext(2, 0, 65_539)];
        assert_matches!(
            convert_sequences_no_repcodes(&mut store, &seqs),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: multiple long lengths"
        );
    }

    #[test]
    fn get1_block_summary_terminator_present() {
        let seqs = vec![ext(2, 2, 5), ext(0, 3, 0), ext(1, 9, 9)];
        let summary = get1_block_summary(&seqs).unwrap();
        assert_eq!(summary.nb_sequences, 2);
        assert_eq!(summary.block_size, 10);
        assert_eq!(summary.lit_size, 5);
    }

    #[test]
    fn get1_block_summary_first_sequence_is_delimiter() {
        let seqs = vec![ext(0, 4, 0)];
        let summary = get1_block_summary(&seqs).unwrap();
        assert_eq!(summary.nb_sequences, 1);
        assert_eq!(summary.block_size, 4);
        assert_eq!(summary.lit_size, 4);
    }

    #[test]
    fn get1_block_summary_missing_terminator_is_error() {
        let seqs = vec![ext(1, 1, 3), ext(1, 1, 3)];
        assert_matches!(
            get1_block_summary(&seqs),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: no block delimiter"
        );
    }

    #[test]
    fn get1_block_summary_terminator_offset_nonzero_is_error() {
        let seqs = vec![ext(1, 1, 3), ext(5, 1, 0)];
        assert_matches!(
            get1_block_summary(&seqs),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: delimiter offset must be 0"
        );
    }

    #[test]
    fn validate_sequence_offset_bound() {
        assert!(validate_sequence(103, 3, 3, 100, 10, 0, false).is_ok());
        assert_matches!(
            validate_sequence(104, 3, 3, 100, 10, 0, false),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: offset too large"
        );
    }

    #[test]
    fn validate_sequence_offset_bound_capped_by_window() {
        assert!(validate_sequence(1027, 3, 3, 2_000, 10, 0, false).is_ok());
        assert_matches!(
            validate_sequence(1028, 3, 3, 2_000, 10, 0, false),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: offset too large"
        );
    }

    #[test]
    fn validate_sequence_offset_bound_includes_dict_size() {
        assert!(validate_sequence(153, 3, 3, 100, 10, 50, false).is_ok());
        assert_matches!(
            validate_sequence(154, 3, 3, 100, 10, 50, false),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: offset too large"
        );
    }

    #[test]
    fn validate_sequence_min_match() {
        assert_matches!(
            validate_sequence(4, 3, 5, 10, 10, 0, false),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: match length too small"
        );
        assert!(validate_sequence(4, 4, 5, 10, 10, 0, false).is_ok());
        assert!(validate_sequence(4, 3, 3, 10, 10, 0, false).is_ok());
        assert!(validate_sequence(4, 3, 5, 10, 10, 0, true).is_ok());
    }

    #[test]
    fn convert_block_sequences_rebuilds_rep_history() {
        let mut store = SeqStore::new();
        let seqs = vec![
            ext(10, 1, 3),
            ext(20, 1, 3),
            ext(30, 1, 3),
            ext(40, 1, 3),
            ext(0, 0, 0),
        ];
        let next_rep =
            convert_block_sequences(&mut store, &seqs, RepHistory::new(), false, 1024).unwrap();
        assert_eq!(store.nb_seq(), 4);
        assert_eq!(store.sequences[0].off_base, 13);
        assert_eq!(next_rep, RepHistory { arr: [40, 30, 20] });
    }

    #[test]
    fn convert_block_sequences_repcode_resolution() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(5, 1, 3), ext(0, 0, 0)];
        let next_rep =
            convert_block_sequences(&mut store, &seqs, RepHistory { arr: [5, 4, 8] }, true, 1024)
                .unwrap();
        assert_eq!(store.sequences[0].off_base, 1);
        // Repcode 1 with litLength != 0 refers to rep[0] itself: history unchanged.
        assert_eq!(next_rep, RepHistory { arr: [5, 4, 8] });
    }

    #[test]
    fn convert_block_sequences_bad_delimiter_is_error() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 1, 3), ext(1, 1, 3)];
        assert_matches!(
            convert_block_sequences(&mut store, &seqs, RepHistory::new(), false, 1024),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: last sequence is not a block delimiter"
        );
    }

    #[test]
    fn convert_block_sequences_max_nb_seq_is_error() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(1, 1, 3), ext(0, 0, 0)];
        assert_matches!(
            convert_block_sequences(&mut store, &seqs, RepHistory::new(), false, 2),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: not enough memory allocated"
        );
    }

    #[test]
    fn convert_block_sequences_no_repcodes_single_sequence_preserves_history() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(10, 1, 3), ext(0, 0, 0)];
        let next_rep = convert_block_sequences(
            &mut store,
            &seqs,
            RepHistory { arr: [9, 7, 5] },
            false,
            1024,
        )
        .unwrap();
        assert_eq!(store.sequences[0].off_base, 13);
        assert_eq!(next_rep, RepHistory { arr: [10, 9, 7] });
    }

    #[test]
    fn convert_block_sequences_no_repcodes_two_sequences_preserves_history() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(10, 1, 3), ext(20, 1, 3), ext(0, 0, 0)];
        let next_rep = convert_block_sequences(
            &mut store,
            &seqs,
            RepHistory { arr: [9, 7, 5] },
            false,
            1024,
        )
        .unwrap();
        assert_eq!(store.nb_seq(), 2);
        assert_eq!(next_rep, RepHistory { arr: [20, 10, 9] });
    }

    #[test]
    fn convert_block_sequences_delimiter_only_keeps_history() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(0, 0, 0)];
        let next_rep = convert_block_sequences(
            &mut store,
            &seqs,
            RepHistory { arr: [9, 7, 5] },
            false,
            1024,
        )
        .unwrap();
        assert_eq!(store.nb_seq(), 0);
        assert_eq!(next_rep, RepHistory { arr: [9, 7, 5] });
    }

    #[test]
    fn convert_block_sequences_repcode_resolution_accepts_match_below_three() {
        let mut store = SeqStore::new();
        let seqs = vec![ext(5, 1, 2), ext(0, 0, 0)];
        let next_rep =
            convert_block_sequences(&mut store, &seqs, RepHistory { arr: [5, 4, 8] }, true, 1024)
                .unwrap();
        assert_eq!(store.sequences[0].off_base, 1);
        assert_eq!(next_rep, RepHistory { arr: [5, 4, 8] });
    }

    fn transfer_params(repcode_resolution: bool, max_nb_seq: usize) -> TransferParams {
        TransferParams {
            validate: false,
            repcode_resolution,
            min_match: 3,
            window_log: 10,
            dict_size: 0,
            max_nb_seq,
        }
    }

    #[test]
    fn transfer_w_block_delim_second_block_rebuilds_rep_history() {
        let seqs = vec![
            ext(8, 8, 12),
            ext(0, 0, 0),
            ext(10, 1, 3),
            ext(20, 1, 3),
            ext(0, 1, 0),
        ];
        let result = transfer_w_block_delim(
            &seqs,
            &[b'a'; 9],
            9,
            SeqPosition {
                idx: 2,
                pos_in_src: 20,
                pos_in_sequence: 0,
            },
            RepHistory { arr: [9, 7, 5] },
            &transfer_params(false, 1024),
        )
        .unwrap();
        assert_eq!(result.consumed, 9);
        assert_eq!(result.store.nb_seq(), 2);
        assert_eq!(result.store.sequences[0].off_base, 13);
        assert_eq!(result.store.sequences[1].off_base, 23);
        assert_eq!(result.next_rep, RepHistory { arr: [20, 10, 9] });
        assert_eq!(result.literals.len(), 3);
        assert_eq!(result.position.idx, 5);
        assert_eq!(result.position.pos_in_src, 21);
    }

    #[test]
    fn transfer_w_block_delim_no_delimiter_is_error() {
        assert_matches!(
            transfer_w_block_delim(
                &[ext(8, 1, 3)],
                &[0; 4],
                4,
                SeqPosition {
                    idx: 0,
                    pos_in_src: 0,
                    pos_in_sequence: 0,
                },
                RepHistory::new(),
                &transfer_params(false, 1024),
            ),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: no block delimiter"
        );
    }

    #[test]
    fn transfer_w_block_delim_max_nb_seq_is_error() {
        assert_matches!(
            transfer_w_block_delim(
                &[ext(8, 1, 3), ext(8, 1, 3), ext(0, 0, 0)],
                &[0; 8],
                8,
                SeqPosition {
                    idx: 0,
                    pos_in_src: 0,
                    pos_in_sequence: 0,
                },
                RepHistory::new(),
                &transfer_params(false, 1),
            ),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: not enough memory allocated"
        );
    }

    #[test]
    fn transfer_w_block_delim_block_size_mismatch_is_error() {
        assert_matches!(
            transfer_w_block_delim(
                &[ext(8, 1, 3), ext(0, 0, 0)],
                &[0; 4],
                5,
                SeqPosition {
                    idx: 0,
                    pos_in_src: 0,
                    pos_in_sequence: 0,
                },
                RepHistory::new(),
                &transfer_params(false, 1024),
            ),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: block size mismatch"
        );
    }

    #[test]
    fn transfer_w_block_delim_offset_overflow_is_error() {
        assert_matches!(
            transfer_w_block_delim(
                &[ext(u32::MAX, 1, 3), ext(0, 0, 0)],
                &[0; 4],
                4,
                SeqPosition {
                    idx: 0,
                    pos_in_src: 0,
                    pos_in_sequence: 0,
                },
                RepHistory::new(),
                &transfer_params(false, 1024),
            ),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: offset too large"
        );
    }

    fn block_kinds(frame: &[u8]) -> Vec<u8> {
        let (_header, rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
        let mut kinds = Vec::new();
        let mut pos = 0;
        while pos < rest.len() {
            let header = u32::from_le_bytes([rest[pos], rest[pos + 1], rest[pos + 2], 0]);
            let kind = ((header >> 1) & 3) as u8;
            let size = (header >> 3) as usize;
            kinds.push(kind);
            pos += 3;
            if kind == 1 {
                pos += 1;
            } else {
                pos += size;
            }
        }
        kinds
    }

    #[test]
    fn compress_sequences_compressed_block_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let seqs = vec![
            ExternalSequence {
                offset: 8,
                lit_length: 8,
                match_length: 152,
                rep: 0,
            },
            ext(0, 0, 0),
        ];
        let frame =
            compress_sequences_vec(&seqs, &src, external_params(params_for(src.len()))).unwrap();
        assert_eq!(block_kinds(&frame), vec![2]);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_huffman_literals_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(192).collect();
        let mut seqs: Vec<ExternalSequence> = (0..12).map(|_| ext(8, 8, 8)).collect();
        seqs.push(ext(0, 0, 0));
        let frame =
            compress_sequences_vec(&seqs, &src, external_params(params_for(src.len()))).unwrap();
        assert_eq!(block_kinds(&frame), vec![2]);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_small_block_is_raw() {
        let src = b"ababa".to_vec();
        let seqs = vec![ext(2, 2, 3), ext(0, 0, 0)];
        let frame =
            compress_sequences_vec(&seqs, &src, external_params(params_for(src.len()))).unwrap();
        assert_eq!(block_kinds(&frame), vec![0]);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_maybe_rle_non_first_block() {
        let first: Vec<u8> = b"abcdefgh".iter().copied().cycle().take(20).collect();
        let mut src = first;
        src.extend([b'A'; 10]);
        let seqs = vec![ext(8, 8, 12), ext(0, 0, 0), ext(1, 1, 9), ext(0, 0, 0)];
        let frame =
            compress_sequences_vec(&seqs, &src, external_params(params_for(src.len()))).unwrap();
        assert_eq!(block_kinds(&frame).len(), 2);
        assert_eq!(block_kinds(&frame)[1], 1);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_two_blocks_no_repcodes_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(52).collect();
        let seqs = vec![
            ext(8, 8, 12),
            ext(0, 0, 0),
            ext(8, 8, 8),
            ext(8, 8, 8),
            ext(0, 0, 0),
        ];
        let frame =
            compress_sequences_vec(&seqs, &src, external_params(params_for(src.len()))).unwrap();
        assert_eq!(block_kinds(&frame).len(), 2);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_and_literals_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let literals: Vec<u8> = src[..8].to_vec();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        let frame = compress_sequences_and_literals_vec(
            &seqs,
            &literals,
            src.len(),
            external_params(params_for(src.len())),
        )
        .unwrap();
        assert_eq!(block_kinds(&frame), vec![2]);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_no_delimiters_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let seqs = vec![ext(8, 8, 152)];
        let mut options = external_params(params_for(src.len()));
        options.sequence_flags.explicit_delimiters = false;
        options.sequence_flags.validate_sequences = true;
        let frame = compress_sequences_vec(&seqs, &src, options).unwrap();
        assert_eq!(block_kinds(&frame), vec![2]);
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_and_literals_repcode_resolution_round_trip() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let literals: Vec<u8> = src[..8].to_vec();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        let mut options = external_params(params_for(src.len()));
        options.sequence_flags.repcode_resolution = true;
        let frame =
            compress_sequences_and_literals_vec(&seqs, &literals, src.len(), options).unwrap();
        assert_eq!(crate::bulk::decompress(&frame, src.len()).unwrap(), src);
    }

    #[test]
    fn compress_sequences_and_literals_rejects_checksum() {
        let seqs = vec![ext(0, 0, 0)];
        let mut params = external_params(params_for(0));
        params.checksum = true;
        let mut dst = vec![0u8; 64];
        assert_matches!(
            compress_sequences_and_literals(&mut dst, 64, &seqs, &[], 0, params),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: checksum not supported"
        );
    }

    #[test]
    fn compress_sequences_cap_0_to_4_is_destination_too_small() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        for cap in [0usize, 1, 2, 3, 4] {
            let mut dst = vec![0u8; cap];
            assert_matches!(
                compress_sequences(&mut dst, cap, &seqs, &src, external_params(params_for(src.len()))),
                Err(e) if matches!(e, Error::DestinationTooSmall)
                    && e.to_string() == "destination buffer is too small"
            );
        }
    }

    #[test]
    fn compress_sequences_empty_cap_header_worst_case() {
        // C `ZSTD_writeFrameHeader` requires `dstCapacity >= 18` before
        // writing the actual (smaller) header; the empty-block check then
        // requires 4 bytes remaining.
        let seqs = vec![ext(0, 0, 0)];
        let mut dst = vec![0u8; 17];
        assert_matches!(
            compress_sequences(&mut dst, 17, &seqs, &[], external_params(params_for(0))),
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small"
        );
        let mut dst = vec![0u8; 18];
        let written =
            compress_sequences(&mut dst, 18, &seqs, &[], external_params(params_for(0))).unwrap();
        assert_eq!(written, 9);
        assert_eq!(
            crate::bulk::decompress(&dst[..written], 0).unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn compress_sequences_exact_cap_ok_and_one_less_is_error() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        let options = external_params(params_for(src.len()));
        let frame = compress_sequences_vec(&seqs, &src, options).unwrap();
        assert!(frame.len() >= 18);
        let mut dst = vec![0u8; frame.len()];
        let written = compress_sequences(&mut dst, frame.len(), &seqs, &src, options).unwrap();
        assert_eq!(written, frame.len());
        assert_eq!(&dst[..written], &frame[..]);
        let mut dst = vec![0u8; frame.len() - 1];
        assert_matches!(
            compress_sequences(&mut dst, frame.len() - 1, &seqs, &src, options),
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small"
        );
    }

    #[test]
    fn compress_sequences_and_literals_cap_0_to_4_is_destination_too_small() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let literals: Vec<u8> = src[..8].to_vec();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        for cap in [0usize, 1, 2, 3, 4] {
            let mut dst = vec![0u8; cap];
            assert_matches!(
                compress_sequences_and_literals(
                    &mut dst,
                    cap,
                    &seqs,
                    &literals,
                    src.len(),
                    external_params(params_for(src.len()))
                ),
                Err(e) if matches!(e, Error::DestinationTooSmall)
                    && e.to_string() == "destination buffer is too small"
            );
        }
    }

    #[test]
    fn compress_sequences_and_literals_exact_cap_ok_and_one_less_is_error() {
        let pattern = b"abcdefgh";
        let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
        let literals: Vec<u8> = src[..8].to_vec();
        let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
        let options = external_params(params_for(src.len()));
        let frame =
            compress_sequences_and_literals_vec(&seqs, &literals, src.len(), options).unwrap();
        assert!(frame.len() >= 18);
        let mut dst = vec![0u8; frame.len()];
        let written = compress_sequences_and_literals(
            &mut dst,
            frame.len(),
            &seqs,
            &literals,
            src.len(),
            options,
        )
        .unwrap();
        assert_eq!(written, frame.len());
        assert_eq!(&dst[..written], &frame[..]);
        let mut dst = vec![0u8; frame.len() - 1];
        assert_matches!(
            compress_sequences_and_literals(
                &mut dst,
                frame.len() - 1,
                &seqs,
                &literals,
                src.len(),
                options,
            ),
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small"
        );
    }

    #[test]
    fn compress_sequences_and_literals_empty_sequences_is_invalid_argument() {
        let mut dst = vec![0u8; 64];
        assert_matches!(
            compress_sequences_and_literals(
                &mut dst,
                64,
                &[],
                &[],
                0,
                external_params(params_for(0))
            ),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: external sequences invalid: empty block"
        );
    }

    #[test]
    fn compress_sequences_and_literals_empty_frame_cap_header_worst_case() {
        let seqs = vec![ext(0, 0, 0)];
        let mut dst = vec![0u8; 17];
        assert_matches!(
            compress_sequences_and_literals(&mut dst, 17, &seqs, &[], 0, external_params(params_for(0))),
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small"
        );
        let mut dst = vec![0u8; 18];
        let written = compress_sequences_and_literals(
            &mut dst,
            18,
            &seqs,
            &[],
            0,
            external_params(params_for(0)),
        )
        .unwrap();
        assert_eq!(written, 9);
        assert_eq!(
            crate::bulk::decompress(&dst[..written], 0).unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn compress_sequences_and_literals_compressed_size_over_block_size_max_is_error() {
        let literals: Vec<u8> = (0..512)
            .map(|i| u8::try_from((i * 37 + 11) % 256).unwrap())
            .collect();
        let seqs = vec![ext(0, 512, 0)];
        let mut options = external_params(params_for(512));
        options.block_size_max = 512;
        let cap = crate::compress_bound(512).unwrap();
        let mut dst = vec![0u8; cap];
        assert_matches!(
            compress_sequences_and_literals(&mut dst, cap, &seqs, &literals, 512, options),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string()
                    == "invalid argument: external sequences invalid: cannot produce uncompressed block"
        );
    }
}
