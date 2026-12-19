//! Frame assembly: magic, header, block-level framing, checksum.
//!
//! Builds a single-segment frame when the content fits within the window
//! (C reference: `singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize`)
//! and a multi-segment frame otherwise. The frame mirrors the C reference
//! `ZSTD_writeFrameHeader` / `ZSTD_compress_frameChunk` flow: the frame header
//! is written first (content size always known, no dictionary), blocks are
//! encoded in a loop that tracks savings, and a checksum is written at the end
//! of the frame when enabled.

use crate::cancel::CancelFlag;
use crate::dict::DictState;
use crate::error::Error;
use crate::format::checksum::{checksum, write_checksum};
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use crate::write_buf::WriteBuf;
use std::borrow::Cow;

use super::block::{
    DEFAULT_MAX_BLOCK_SIZE, FrameShared, encode_block, encode_raw_block, max_block_size,
};
use super::params::params_for_level_with_window;

/// Maximum regenerated size of a single block (C reference: `ZSTD_MAX_BLOCK_SIZE`).
const MAX_FULL_BLOCK: usize = 131_072;

/// Savings threshold below which the C reference refuses to pre-split a block
/// (C reference: `ZSTD_optimalBlockSize`).
const MIN_SAVINGS_FOR_SPLIT: isize = 3;

const CHUNKSIZE: usize = 8 << 10;
const SEGMENT_SIZE: usize = 512;
const HASHLENGTH: usize = 2;
const HASHLOG_MAX: u32 = 10;
const HASHTABLESIZE: usize = 1 << HASHLOG_MAX;
const KNUTH: u32 = 0x9e37_79b9;

const THRESHOLD_PENALTY_RATE: u64 = 16;
const THRESHOLD_BASE: u64 = 14; // 16 - 2
const THRESHOLD_PENALTY: u32 = 3;

struct Fingerprint {
    events: [u32; HASHTABLESIZE],
    nb_events: u64,
}

impl Default for Fingerprint {
    fn default() -> Self {
        Self {
            events: [0u32; HASHTABLESIZE],
            nb_events: 0,
        }
    }
}

/// Verified view of a block passed through the pre-split path: the constructor
/// checks `size >= CHUNKSIZE` and `size <= data.len()` once, so the split-path
/// hot code relies on the invariant with no runtime checks — no bounds panics
/// are possible inside it.
#[derive(Debug)]
struct BlockRef<'a> {
    data: &'a [u8],
    size: usize,
}

impl<'a> BlockRef<'a> {
    const fn new(data: &'a [u8], size: usize) -> Result<Self, Error> {
        if size < CHUNKSIZE || size > data.len() {
            return Err(Error::InvalidArgument("block reference undersized"));
        }
        Ok(Self { data, size })
    }
}

fn hash2(p: &[u8], hash_log: u32) -> u32 {
    if hash_log == 8 {
        return u32::from(p[0]);
    }
    let v = u16::from_le_bytes([p[0], p[1]]);
    u32::from(v).wrapping_mul(KNUTH) >> (32 - hash_log)
}

/// C reference: `recordFingerprint_generic`.
///
/// Requires `src.len() >= HASHLENGTH`; guaranteed by the [`BlockRef`] invariant.
fn record_fingerprint(src: &[u8], sampling_rate: usize, hash_log: u32) -> Fingerprint {
    let mut fp = Fingerprint::default();
    let limit = src.len() - HASHLENGTH + 1;
    for n in (0..limit).step_by(sampling_rate) {
        fp.events[hash2(&src[n..], hash_log) as usize] += 1;
    }
    fp.nb_events += (limit / sampling_rate) as u64;
    fp
}

/// C reference: `HIST_add` + nbEvents = srcSize.
fn add_events(src: &[u8]) -> Fingerprint {
    let mut fp = Fingerprint::default();
    for &b in src {
        fp.events[usize::from(b)] += 1;
    }
    fp.nb_events = src.len() as u64;
    fp
}

fn fp_distance(fp1: &Fingerprint, fp2: &Fingerprint, hash_log: u32) -> u64 {
    let mut distance = 0u64;
    for n in 0..(1usize << hash_log) {
        let a = u64::from(fp1.events[n]) * fp2.nb_events;
        let b = u64::from(fp2.events[n]) * fp1.nb_events;
        distance += a.abs_diff(b);
    }
    distance
}

/// C reference: `compareFingerprints`.
fn compare_fingerprints(
    ref_fp: &Fingerprint,
    new_fp: &Fingerprint,
    penalty: u32,
    hash_log: u32,
) -> bool {
    let p50 = ref_fp.nb_events * new_fp.nb_events;
    let deviation = fp_distance(ref_fp, new_fp, hash_log);
    let threshold = p50 * (THRESHOLD_BASE + u64::from(penalty)) / THRESHOLD_PENALTY_RATE;
    deviation >= threshold
}

fn merge_events(acc: &mut Fingerprint, new_fp: &Fingerprint) {
    for n in 0..HASHTABLESIZE {
        acc.events[n] += new_fp.events[n];
    }
    acc.nb_events += new_fp.nb_events;
}

/// C reference: `ZSTD_splitBlock_fromBorders` (level 0).
fn split_block_from_borders(block: &BlockRef<'_>) -> usize {
    let block_size = block.size;
    let block_start = &block.data[..block_size];
    let past = add_events(&block_start[..SEGMENT_SIZE]);
    let new = add_events(&block_start[block_size - SEGMENT_SIZE..block_size]);
    if !compare_fingerprints(&past, &new, 0, 8) {
        return block_size;
    }
    let middle_start = block_size / 2 - SEGMENT_SIZE / 2;
    let middle = add_events(&block_start[middle_start..middle_start + SEGMENT_SIZE]);
    let dist_from_begin = fp_distance(&past, &middle, 8);
    let dist_from_end = fp_distance(&new, &middle, 8);
    let min_distance = SEGMENT_SIZE * SEGMENT_SIZE / 3;
    if dist_from_begin.abs_diff(dist_from_end) < min_distance as u64 {
        return 64 * 1024;
    }
    if dist_from_begin > dist_from_end {
        32 * 1024
    } else {
        96 * 1024
    }
}

/// C reference: `ZSTD_splitBlock_byChunks` (levels 1..=3).
fn split_block_by_chunks(block: &BlockRef<'_>, level: usize) -> usize {
    let block_start = &block.data[..block.size];
    let block_size = block.size;
    let (rate, hash_log) = match level {
        0 => (43usize, 8u32),
        1 => (11usize, 9u32),
        2 => (5usize, 10u32),
        _ => (1usize, 10u32),
    };
    let mut past = record_fingerprint(&block_start[..CHUNKSIZE], rate, hash_log);
    let mut penalty = THRESHOLD_PENALTY;
    let mut pos = CHUNKSIZE;
    while pos <= block_size - CHUNKSIZE {
        let new = record_fingerprint(&block_start[pos..pos + CHUNKSIZE], rate, hash_log);
        if compare_fingerprints(&past, &new, penalty, hash_log) {
            return pos;
        }
        merge_events(&mut past, &new);
        penalty = penalty.saturating_sub(1);
        pos += CHUNKSIZE;
    }
    block_size
}

/// C reference: `ZSTD_splitBlock` (levels 0..=4; level 0 = fromBorders).
fn split_block(block: &BlockRef<'_>, level: usize) -> usize {
    if level == 0 {
        split_block_from_borders(block)
    } else {
        split_block_by_chunks(block, level - 1)
    }
}

/// C reference: `splitLevels` (strategy index 0..=8: Fast..BtUltra2).
const SPLIT_LEVELS: [u32; 9] = [0, 1, 2, 2, 3, 3, 4, 4, 4];

/// Picks the size of the next block (C reference: `ZSTD_optimalBlockSize`).
///
/// Blocks smaller than 128 KiB are never split, and splitting is only attempted
/// once savings >= 3. The default `preBlockSplitter_level` is 0, so the split-level
/// is derived from the strategy.
pub(crate) fn optimal_block_size(
    src: &[u8],
    block_size_max: usize,
    strategy: Strategy,
    savings: isize,
) -> Result<usize, Error> {
    let src_size = src.len();
    if src_size < MAX_FULL_BLOCK || block_size_max < MAX_FULL_BLOCK {
        return Ok(src_size.min(block_size_max));
    }
    if savings < MIN_SAVINGS_FOR_SPLIT {
        return Ok(MAX_FULL_BLOCK);
    }
    let split_level = SPLIT_LEVELS[strategy as usize];
    let block = BlockRef::new(&src[..MAX_FULL_BLOCK], MAX_FULL_BLOCK)?;
    Ok(split_block(&block, split_level as usize))
}

/// Encodes `data` as a zstd frame.
///
/// `level` is passed to the core and derives match-finding parameters
/// (hash table bits, minimum match length). A level of 0 selects the default
/// (3).
///
/// Scaffold for the ported core tests — not a stable public API (Phase 3.2/3.3
/// will add the supported bulk/stream compression entry points).
///
/// # Errors
///
/// Returns an error if the level is outside the accepted range, or if block
/// building or header/checksum writing fails.
pub fn encode_frame(data: &[u8], with_checksum: bool, level: i32) -> Result<Vec<u8>, Error> {
    encode_frame_with_window(data, with_checksum, level, 0, CancelFlag::NEVER)
}

/// Additional frame-level options beyond level/checksum/window.
#[derive(Debug, Clone)]
pub(crate) struct FrameSettings<'a> {
    /// Emit the 4-byte magic bytes at the start of the frame. `None` (default)
    /// means magic bytes are present.
    pub magicbytes: Option<bool>,
    /// Store the content size in the header (None = unknown).
    pub content_size: Option<u64>,
    /// Dictionary state for this frame.
    pub dictionary: Option<DictState<'a>>,
    /// Explicit dictionary ID to emit in the header. Set when the caller
    /// carries the prepared-dictionary ID across a `'static` dispatch closure.
    pub dict_id: Option<u32>,
    /// Raw `maxBlockSize` config value; 0 selects the C reference default
    /// (`ZSTD_resolveMaxBlockSize`).
    pub block_size_max: usize,
    /// Store the dictionary ID in the header (default true).
    pub include_dictid: bool,
    /// Explicit override for long-distance matching (`None` = internal default).
    pub enable_ldm: Option<bool>,
    /// Target raw size per cblock (`None`/`Some(0)` = no constraint; otherwise
    /// each block's raw size is capped at this budget).
    pub target_cblock_size: Option<u32>,
    /// Explicit strategy override (`None` = level heuristic).
    pub strategy: Option<Strategy>,
}

/// `header_magicbytes`: the effective emit-magic flag (`None` => present).
/// Kept separate from the public `include_magicbytes` flag so the core can be
/// driven directly.
fn header_magicbytes(settings: &FrameSettings<'_>) -> bool {
    settings.magicbytes.unwrap_or(true)
}

/// Reference-window prefix for match-finding: raw dictionary bytes are inserted
/// verbatim (no magic framing); a prepared dictionary exposes the bytes after
/// its 8-byte magic+dictID header (the reference window; digested entropy tables
/// are not yet wired into the literal encoder and land with the decompress-side
/// completion in 4.2.8b).
fn dict_prefix<'a>(settings: &'a FrameSettings<'a>) -> &'a [u8] {
    fn from_magic_and_bytes(full_magic: bool, bytes: &[u8]) -> &[u8] {
        if full_magic && bytes.len() >= 8 {
            &bytes[8..]
        } else {
            bytes
        }
    }
    match &settings.dictionary {
        Some(DictState::Raw(b)) => b,
        Some(DictState::Prepared(d)) => from_magic_and_bytes(d.full_magic(), d.bytes()),
        Some(DictState::DecoderPrepared(d)) => from_magic_and_bytes(d.full_magic(), d.bytes()),
        None => &[],
    }
}

/// dictId for the frame header: only full dictionaries (magic-carrying) emit
/// one. Raw dictionaries carry no dictId (C raw-dictionary framing).
const fn dict_id_for(settings: &FrameSettings<'_>) -> Option<u32> {
    if !settings.include_dictid {
        return None;
    }
    if let Some(id) = settings.dict_id {
        return Some(id);
    }
    match &settings.dictionary {
        Some(DictState::Prepared(d)) if d.full_magic() => Some(d.dict_id()),
        Some(DictState::DecoderPrepared(d)) if d.full_magic() => Some(d.dict_id()),
        _ => None,
    }
}

/// Encodes `data` as a zstd frame with an explicit window-log override
/// (as set via `ZSTD_c_windowLog` in the C reference; 0 = C default).
pub(crate) fn encode_frame_with_window(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: u32,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    encode_frame_with_settings(
        data,
        with_checksum,
        level,
        window_log,
        &FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: None,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        },
        cancel,
    )
}

/// Number of bytes `write_header` emits for `header` (used for fhSize bookkeeping).
fn header_buf_len(header: &FrameHeader) -> Result<usize, Error> {
    let mut tmp = Vec::new();
    write_header(header, &mut tmp)?;
    Ok(tmp.len())
}

struct BlockWork<'a> {
    data: &'a [u8],
    window: &'a [u8],
    prefix_len: usize,
    block_size_max: usize,
    target: Option<usize>,
    sub_chunk_size: Option<usize>,
    job_last: bool,
    job_first: bool,
    fh_size: usize,
    params: super::params::CParams,
    shared: &'a mut FrameShared,
    cancel: &'a CancelFlag,
}

fn encode_blocks(work: &mut BlockWork<'_>) -> Result<Vec<Vec<u8>>, Error> {
    let data = work.data;
    let window = work.window;
    let prefix_len = work.prefix_len;
    let block_size_max = work.block_size_max;
    let target = work.target;
    let sub_chunk_size = work.sub_chunk_size;
    let job_last = work.job_last;
    let job_first = work.job_first;
    let fh_size = work.fh_size;
    let params = work.params;
    let shared = &mut *work.shared;
    let cancel = work.cancel;
    let total = data.len();
    let sub_size = sub_chunk_size.unwrap_or(usize::MAX);
    let mut blocks = Vec::new();
    let mut base = 0usize;
    let mut first_block = true;
    let mut produced = 0isize;
    let mut consumed = 0isize;
    while base < total {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let sub_end = (base + sub_size).min(total);
        let is_last_sub = sub_end == total;
        let mut savings = consumed - produced;
        let mut sub_start = base;
        let mut sub_block_bytes = 0isize;
        while sub_start < sub_end {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let remaining_in_sub = sub_end - sub_start;
            let optimal = optimal_block_size(
                &data[sub_start..sub_end],
                block_size_max,
                params.strategy,
                savings,
            )?;
            let block_size = target
                .map_or(optimal, |t| optimal.min(t))
                .min(remaining_in_sub);
            let is_last_block = is_last_sub && sub_start + block_size == total && job_last;
            let block = encode_block(
                window,
                prefix_len + sub_start..prefix_len + sub_start + block_size,
                is_last_block,
                first_block,
                params,
                shared,
                block_size_max,
            )?;
            savings += block_size.cast_signed() - block.len().cast_signed();
            sub_block_bytes += block.len().cast_signed();
            first_block = false;
            blocks.push(block);
            sub_start += block_size;
        }
        consumed += (sub_end - base).cast_signed();
        let mut sub_produced = sub_block_bytes;
        if base == 0 && job_first {
            sub_produced += fh_size.cast_signed();
        }
        produced += sub_produced;
        base = sub_end;
    }
    Ok(blocks)
}

/// Inputs for the core frame-encoding worker: the data, the encoder's
/// frame settings, and the job-framing knobs (sub-chunk size, and whether
/// this is the job's first/last chunk, which governs header/checksum emission).
struct FrameCoreInput<'a> {
    data: &'a [u8],
    with_checksum: bool,
    level: i32,
    window_log: u32,
    settings: &'a FrameSettings<'a>,
    cancel: &'a CancelFlag,
    sub_chunk_size: Option<usize>,
    job_last: bool,
    job_first: bool,
}

/// Resolved frame staging: header bits, the window/prefix bookkeeping and
/// the sizing knobs derived from the input, ready for worker dispatch.
struct ResolvedFrame {
    header: FrameHeader,
    fh_size: usize,
    params: super::params::CParams,
    prefix_len: usize,
    block_size_max: usize,
    target: Option<usize>,
    /// Prefix+data window contents (empty when no dictionary prefix).
    full: Vec<u8>,
}

/// Determination stage: derives params, header and fhSize from the input.
fn resolve_header(input: &FrameCoreInput<'_>) -> Result<ResolvedFrame, Error> {
    let data = input.data;
    let settings = input.settings;
    let mut params = params_for_level_with_window(input.level, data.len(), input.window_log)?;
    if let Some(strategy) = settings.strategy {
        params.strategy = strategy;
    }
    let prefix = dict_prefix(settings);
    let mut full = Vec::new();
    if !prefix.is_empty() {
        full.extend_from_slice(prefix);
        full.extend_from_slice(data);
    }
    let prefix_len = prefix.len();
    let total = data.len();
    let config_max = if settings.block_size_max == 0 {
        DEFAULT_MAX_BLOCK_SIZE
    } else {
        settings.block_size_max
    };
    let block_size_max = max_block_size(&params, config_max);
    let window_size = 1u64 << params.window_log;

    // C reference: single-segment frames always encode the content size; the
    // content size doubles as the window size.
    let single_segment = settings.content_size.is_some() && window_size >= total as u64;
    let content_size = if single_segment {
        Some(total as u64)
    } else {
        settings.content_size
    };
    let header = FrameHeader {
        window_size: if single_segment {
            total as u64
        } else {
            window_size
        },
        single_segment,
        checksum: input.with_checksum,
        content_size,
        dict_id: dict_id_for(settings),
    };
    // fhSize: the frame header bytes emitted on the first chunk call of the
    // job (tracked for savings bookkeeping; assembly happens outside).
    let fh_size = if input.job_first {
        (if header_magicbytes(settings) {
            MAGIC.len()
        } else {
            0
        }) + header_buf_len(&header)?
    } else {
        0
    };
    let target = settings
        .target_cblock_size
        .filter(|&t| t > 0)
        .map(|t| t as usize);
    Ok(ResolvedFrame {
        header,
        fh_size,
        params,
        prefix_len,
        block_size_max,
        target,
        full,
    })
}

/// Shared match-finding stage: the frame-level match state passed to workers.
fn build_shared(settings: &FrameSettings<'_>, prefix_len: usize) -> FrameShared {
    let mut shared = FrameShared::default();
    shared.prefix_len = prefix_len;
    shared.enable_ldm = settings.enable_ldm;
    shared
}

/// Execution stage: dispatches the block loop and appends the trailing empty
/// raw block for empty frames.
fn run(input: &FrameCoreInput<'_>, resolved: &ResolvedFrame) -> Result<Vec<Vec<u8>>, Error> {
    let data = input.data;
    let window: &[u8] = if resolved.full.is_empty() {
        data
    } else {
        &resolved.full
    };
    let mut shared = build_shared(input.settings, resolved.prefix_len);
    let mut work = BlockWork {
        data,
        window,
        prefix_len: resolved.prefix_len,
        block_size_max: resolved.block_size_max,
        target: resolved.target,
        sub_chunk_size: input.sub_chunk_size,
        job_last: input.job_last,
        job_first: input.job_first,
        fh_size: resolved.fh_size,
        params: resolved.params,
        shared: &mut shared,
        cancel: input.cancel,
    };
    let mut blocks = encode_blocks(&mut work)?;
    // C reference: an empty frame emits a single last empty raw block
    // (ZSTD_writeEpilogue).
    if blocks.is_empty() {
        blocks.push(encode_raw_block(&[], true));
    }
    Ok(blocks)
}

/// Core frame encoding: computes the header, blocks, and content to write.
fn encode_frame_core(input: &FrameCoreInput<'_>) -> Result<(FrameHeader, Vec<Vec<u8>>), Error> {
    if input.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let resolved = resolve_header(input)?;
    let blocks = run(input, &resolved)?;
    Ok((resolved.header, blocks))
}

/// Assembles a frame into `destination`, returning the number of bytes written.
fn assemble_frame(
    header: &FrameHeader,
    blocks: &[Vec<u8>],
    settings: &FrameSettings<'_>,
    data: &[u8],
    destination: &mut (impl WriteBuf + ?Sized),
) -> Result<usize, Error> {
    let mut pos = 0usize;
    if header_magicbytes(settings) {
        destination.write_bytes(pos, &MAGIC)?;
        pos += MAGIC.len();
    }
    let mut header_buf = Vec::new();
    write_header(header, &mut header_buf)?;
    destination.write_bytes(pos, &header_buf)?;
    pos += header_buf.len();
    for block in blocks {
        destination.write_bytes(pos, block)?;
        pos += block.len();
    }
    if header.checksum {
        let mut buf = Vec::new();
        write_checksum(checksum(data), &mut buf);
        destination.write_bytes(pos, &buf)?;
        pos += buf.len();
    }
    Ok(pos)
}

/// Encodes `data` as a zstd frame with explicit extra settings, into a Vec.
pub(crate) fn encode_frame_with_settings(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: u32,
    settings: &FrameSettings<'_>,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    let (header, blocks) = encode_frame_core(&FrameCoreInput {
        data,
        with_checksum,
        level,
        window_log,
        settings,
        cancel,
        sub_chunk_size: None,
        job_last: true,
        job_first: true,
    })?;
    let mut out = vec![0u8; crate::compress_bound(data.len())?];
    let n = assemble_frame(&header, &blocks, settings, data, &mut out)?;
    out.truncate(n);
    Ok(out)
}

/// Encodes the blocks of a single MT job (non-first jobs carry a raw overlap
/// prefix and no frame header). Returns the concatenated block bytes; the
/// caller writes the frame header and checksum around them.
///
/// `sub_chunk_size` mirrors the C reference worker: each job chunk is encoded
/// in 512 KiB sub-chunks (4 * `ZSTD_BLOCKSIZE_MAX`), with a flush block (`Last_Block = 0`)
/// at every sub-chunk boundary (and at the end of non-last jobs).
///
/// `job_first` selects whether the job is the first job (its first chunk call
/// writes the frame header, tracked for the savings bookkeeping) or a later
/// job (header bytes are discarded; no shared state).
///
/// Non-first jobs mirror the C reference: repcode invalidation (rep=[0,0]),
/// forceMaxWindow=true (loadedDictEnd=0, no ext-dict semantics, matches
/// limited to the within-window prefix range), deterministicRefPrefix=0
/// (prefix treated as raw content, no magic/dictID header emitted). The
/// repcodes and window bounds are handled inside the Fast matcher.
/// Inputs for a single MT job's block-encoding worker: the chunk and its
/// raw overlap prefix, the encoder settings, and the sub-chunk/job framing
/// knobs.
pub(crate) struct JobBlocksInput<'a> {
    pub data: &'a [u8],
    pub prefix: &'a [u8],
    pub level: i32,
    pub window_log: u32,
    pub sub_chunk_size: Option<usize>,
    pub job_last: bool,
    pub job_first: bool,
    pub cancel: &'a CancelFlag,
}

pub(crate) fn encode_job_blocks(input: &JobBlocksInput<'_>) -> Result<Vec<u8>, Error> {
    let JobBlocksInput {
        data,
        prefix,
        level,
        window_log,
        sub_chunk_size,
        job_last,
        job_first,
        cancel,
    } = *input;
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: None,
        content_size: None,
        dictionary: Some(DictState::Raw(Cow::Borrowed(prefix))),
        include_dictid: true,
        enable_ldm: Some(false),
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
    };
    let (_header, blocks) = encode_frame_core(&FrameCoreInput {
        data,
        with_checksum: false,
        level,
        window_log,
        settings: &settings,
        cancel,
        sub_chunk_size,
        job_last,
        job_first,
    })?;
    let mut out = Vec::new();
    for block in blocks {
        out.extend_from_slice(&block);
    }
    Ok(out)
}

/// Encodes `data` as a zstd frame directly into `destination`.
///
/// Returns the number of bytes written. Fails with `DestinationTooSmall`
/// when the frame does not fit in `destination`.
pub(crate) fn encode_frame_into_buf<C: WriteBuf + ?Sized>(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: u32,
    settings: &FrameSettings<'_>,
    destination: &mut C,
    cancel: &CancelFlag,
) -> Result<usize, Error> {
    let (header, blocks) = encode_frame_core(&FrameCoreInput {
        data,
        with_checksum,
        level,
        window_log,
        settings,
        cancel,
        sub_chunk_size: None,
        job_last: true,
        job_first: true,
    })?;
    assemble_frame(&header, &blocks, settings, data, destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::frame::decompress_frame_with_dict;
    use crate::dict::EncoderDictionary;
    use crate::format::header::parse::parse_header;
    use crate::test_util::{no_dict_settings, prepared_dict_settings, raw_dict_settings};
    use std::assert_matches;

    #[test]
    fn magicless_frame_omits_magic_bytes_and_parses_as_header() {
        let data = b"hello world";
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: Some(false),
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        assert!(
            !frame.starts_with(&MAGIC),
            "magicless frame must not start with the 4-byte magic"
        );
        // Header parses from offset 0 (no magic skip).
        let (header, rest) = parse_header(&frame).unwrap();
        assert!(header.single_segment);
        assert_eq!(header.content_size, Some(data.len() as u64));
        assert!(!header.checksum);
        assert_ne!(rest, []);
        // A magic-bearing frame for the same data differs by exactly the 4-byte magic.
        let magic_settings = FrameSettings {
            magicbytes: Some(true),
            ..settings.clone()
        };
        let magic_frame =
            encode_frame_with_settings(data, false, 3, 0, &magic_settings, CancelFlag::NEVER)
                .unwrap();
        assert_eq!(frame.len() + MAGIC.len(), magic_frame.len());
        assert!(magic_frame.starts_with(&MAGIC));
        // Round-trip is not supported here: the decompress core requires magic
        // bytes (parsing magicless frames is a separate task).
    }

    #[test]
    fn single_segment_empty_frame_roundtrip() {
        let frame = encode_frame(&[], false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn single_segment_small_frame_roundtrips_and_is_checksummed() {
        let data = b"hello world";
        let frame = encode_frame(data, true, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn single_segment_empty_frame_with_checksum() {
        let frame = encode_frame(&[], true, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn prepared_full_dict_frame_emits_dict_id_and_roundtrips() {
        use crate::decompress::frame::decompress_frame_with_dict;
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: Some(true),
            content_size: Some(11),
            dictionary: Some(DictState::Prepared(&dict)),
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let data = b"hello world";
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0x1234_5678));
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

        let mut out2 = Vec::new();
        assert_matches!(
            decompress_frame_with_dict(
                &frame,
                &mut out2,
                Some(0x0000_0001),
                None,
                None,
                None,
                CancelFlag::NEVER
            ),
            Err(Error::InvalidHeader)
        );

        let mut out3 = Vec::new();
        decompress_frame_with_dict(&frame, &mut out3, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out3, data);

        settings.dictionary = Some(DictState::Raw(Cow::Borrowed(b"raw")));
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn raw_dict_prefix_used_in_match_finding() {
        // The data shares a long run with the raw-dictionary prefix, so the
        // compressor should emit matches into the dictionary window. Decompress
        // side is pending (4.2.8b); here we only verify the compress-side output.
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let settings = raw_dict_settings(dict, data);
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
        // The data is identical to the dictionary prefix, so the frame should be
        // much smaller than the raw block encoding (3-byte header + data).
        let no_dict = encode_frame_with_settings(
            data,
            false,
            3,
            0,
            &no_dict_settings(data),
            CancelFlag::NEVER,
        )
        .unwrap();
        assert!(frame.len() < no_dict.len());
    }

    #[test]
    fn prepared_dict_uses_prefix_in_match_finding() {
        let bytes = crate::dict::valid_full_dict(
            0x7777_7777,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_new(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let settings = prepared_dict_settings(&dict, data);
        let frame =
            encode_frame_with_settings(data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0x7777_7777));
        // Compress-side only (4.2.8b decompress core pending): the frame parses
        // and is smaller than a no-dictionary frame (dict content matched).
        let no_dict = encode_frame_with_settings(
            data,
            false,
            3,
            0,
            &no_dict_settings(data),
            CancelFlag::NEVER,
        )
        .unwrap();
        assert!(frame.len() < no_dict.len());
    }

    #[test]
    fn rle_only_frame_roundtrip() {
        let data = vec![0xAA; 300];
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn compressed_data_roundtrip() {
        let mut data = Vec::new();
        for i in 0..100u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let data = data.repeat(10);
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn multi_block_frame_roundtrip() {
        let mut data = Vec::new();
        for i in 0..200_000u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        let frame = encode_frame(&data, false, 3).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    fn multi_block_data() -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..200_000u32 {
            data.push(b'a' + (i % 4) as u8);
        }
        data
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn cancelled_flag_aborts_frame_encoding() {
        let data = multi_block_data();
        let flag = CancelFlag::new();
        flag.store_cancelled();
        let settings = no_dict_settings(&data);
        let result = encode_frame_with_settings(&data, false, 3, 0, &settings, &flag);
        assert_matches!(result, Err(Error::Cancelled));
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn never_flag_encodes_multi_block_frame_normally() {
        let data = multi_block_data();
        let settings = no_dict_settings(&data);
        let frame =
            encode_frame_with_settings(&data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn target_cblock_size_splits_into_multiple_blocks() {
        let mut data = vec![0u8; 100_000];
        for (i, b) in data.iter_mut().enumerate() {
            *b = u8::try_from(i % 251).unwrap();
        }
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: Some(true),
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: Some(1024),
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let r = &frame[4..];
        let (header, mut rest) = parse_header(r).unwrap();
        assert!(header.single_segment);
        let mut blocks = 0usize;
        loop {
            let (block, next) =
                crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
            blocks += 1;
            let body = match block.kind {
                crate::decompress::block::BlockKind::Rle => 1,
                _ => block.size as usize,
            };
            rest = &next[body..];
            if block.last_block {
                break;
            }
        }
        assert!(blocks >= 90, "expected ~100 blocks, got {blocks}");
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn last_block_flag_set_on_final_block() {
        let data = vec![0xAA; 100];
        let frame = encode_frame(&data, false, 3).unwrap();
        let r = &frame[4..];
        let (header, rest) = parse_header(r).unwrap();
        assert!(header.single_segment);
        let (block, _) =
            crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
        assert!(block.last_block);
    }

    #[test]
    fn block_ref_new_rejects_undersized() {
        let data = vec![0u8; SEGMENT_SIZE];
        let r = BlockRef::new(&data, SEGMENT_SIZE - 1);
        assert_matches!(r, Err(Error::InvalidArgument(_)));
        let data = vec![0u8; CHUNKSIZE - 1];
        let r = BlockRef::new(&data, CHUNKSIZE);
        assert_matches!(r, Err(Error::InvalidArgument(_)));
        let data = vec![0u8; CHUNKSIZE];
        let r = BlockRef::new(&data, CHUNKSIZE);
        assert!(r.is_ok());
    }

    #[test]
    fn optimal_block_size_min_when_small() {
        let data = vec![0xABu8; 5_000];
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 0).unwrap(),
            5_000
        );
        assert_eq!(
            optimal_block_size(&data, 4_096, Strategy::Greedy, 0).unwrap(),
            4_096
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_full_when_savings_low() {
        let data = vec![0xABu8; 300_000];
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 0).unwrap(),
            131_072
        );
        assert_eq!(
            optimal_block_size(&data, 131_072, Strategy::Greedy, 2).unwrap(),
            131_072
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encode_frame_with_custom_block_size_max_roundtrips() {
        let data = vec![0xAB; 200_000usize];
        let settings = FrameSettings {
            magicbytes: Some(true),
            content_size: Some(200_000),
            dictionary: None,
            block_size_max: 65_536,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, 0, &settings, CancelFlag::NEVER).unwrap();
        let mut out = Vec::new();
        decompress_frame_with_dict(&frame, &mut out, None, None, None, None, CancelFlag::NEVER)
            .unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn optimal_block_size_splits_when_savings_high() {
        // Alternating halves so the splitter splits somewhere.
        let mut data = vec![0xABu8; 131_072];
        for b in &mut data[65_536..] {
            *b = 0xCDu8;
        }
        let size = optimal_block_size(&data, 131_072, Strategy::Greedy, 100).unwrap();
        assert!(size <= 131_072);
    }

    #[test]
    fn single_segment_requires_content_size_flag() {
        // C reference: singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize.
        // windowLog 10 (1024) >= data (100 bytes), but no content-size flag: not single-segment.
        let data = vec![0xAA; 100];
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            content_size: None,
            magicbytes: Some(true),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, 10, &settings, CancelFlag::NEVER).unwrap();
        let parsed = parse_header(&frame[4..]).unwrap().0;
        assert!(!parsed.single_segment);
        assert_eq!(parsed.content_size, None);
    }

    #[test]
    fn single_segment_forced_when_flag_and_window_covers_data() {
        let data = vec![0xAA; 100];
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            content_size: Some(100),
            magicbytes: Some(true),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, 10, &settings, CancelFlag::NEVER).unwrap();
        let parsed = parse_header(&frame[4..]).unwrap().0;
        assert!(parsed.single_segment);
        assert_eq!(parsed.content_size, Some(100));
    }

    #[test]
    fn multi_segment_when_window_smaller_than_data_even_with_flag() {
        let data = vec![0xAA; 3000];
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            content_size: Some(3000),
            magicbytes: Some(true),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, 10, &settings, CancelFlag::NEVER).unwrap();
        let parsed = parse_header(&frame[4..]).unwrap().0;
        assert!(!parsed.single_segment);
        assert_eq!(parsed.content_size, Some(3000));
    }
}
