//! Frame assembly: magic, header, block-level framing, checksum.
//!
//! Builds a single-segment frame when the content fits within the window
//! (C reference: `singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize`)
//! and a multi-segment frame otherwise. The frame mirrors the C reference
//! `ZSTD_writeFrameHeader` / `ZSTD_compress_frameChunk` flow: the frame header
//! is written first (content size always known, no dictionary), blocks are
//! encoded in a loop that tracks savings, and a checksum is written at the end
//! of the frame when enabled.

use crate::cancel::{CancelCheck, NeverCancelled};
use crate::dict::{DictState, dict_prefix};
use crate::error::Error;
use crate::format::checksum::{checksum, write_checksum};
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use crate::write_buf::WriteBuf;
use std::borrow::Cow;
use std::num::NonZeroU8;
use std::num::NonZeroU32;
use std::num::NonZeroUsize;

use super::block::{
    BlockPipelineCtx, DEFAULT_MAX_BLOCK_SIZE, EncodeBlockCtx, FrameShared, MIN_PRESKIP_SIZE,
    PrevHufTable, TargetCblockCtx, TargetCblockFlags, build_sequences, encode_block,
    encode_raw_block, max_block_size, target_cblock_encode_block,
};
use super::huffman::HuffmanTable;
use super::params::{
    adjust_cparams, attach_dict_cutoff, attach_main_params_for_level, cdict_params_for_level,
    clamp_params, params_for_level_and_size, resolve_row_match_finder,
};
use super::sequences::{RepeatMode, SeqStore, seq_to_codes};
use super::split_plan::optimal_block_size;
use super::strategy::greedy_row::advance_hash_salt;
use crate::common::REP_START;
use crate::compress::ldm::RawSeqStore;
use crate::workspace::CompressWorkspace;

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
    encode_frame_with_window(data, with_checksum, level, None, true, NeverCancelled)
}

/// Additional frame-level options beyond level/checksum/window.
#[derive(Debug, Clone)]
pub(crate) struct FrameSettings<'a> {
    /// Emit the 4-byte magic bytes at the start of the frame. `None` (default)
    /// means magic bytes are present.
    pub magicbytes: bool,
    /// Store the content size in the header (None = unknown).
    pub content_size: Option<u64>,
    /// Dictionary state for this frame.
    pub dictionary: Option<DictState<'a>>,
    /// Explicit dictionary ID to emit in the header. This override exists only
    /// for the sync-parallel flush path: its dispatch closures are `'static`
    /// and cannot borrow the dictionary, so the dict id is injected here.
    /// Bulk and async callers pass `None` and have the id read from the
    /// prepared dictionary inside `dict_id_for`.
    pub dict_id: Option<NonZeroU32>,
    /// Raw `maxBlockSize` config value; 0 selects the C reference default
    /// (`ZSTD_resolveMaxBlockSize`).
    pub block_size_max: usize,
    /// Store the dictionary ID in the header (default true).
    pub include_dictid: bool,
    /// Explicit override for long-distance matching (`None` = internal default).
    pub enable_ldm: Option<bool>,
    /// Target raw size per cblock (`None`/`Some(0)` = no constraint; otherwise
    /// each block's raw size is capped at this budget).
    pub target_cblock_size: Option<NonZeroU32>,
    /// Explicit strategy override (`None` = level heuristic).
    pub strategy: Option<Strategy>,
    /// Explicit hash-log override (`None` = level heuristic).
    pub hash_log: Option<NonZeroU8>,
    /// Explicit chain-log override (`None` = level heuristic).
    pub chain_log: Option<NonZeroU8>,
    /// Explicit search-log override (`None` = level heuristic).
    pub search_log: Option<NonZeroU8>,
    /// Explicit minimum-match override (`None` = level heuristic).
    pub min_match: Option<crate::compress::params::MinMatch>,
    /// Explicit target-length override (`None` = level heuristic).
    pub target_length: Option<u32>,
    /// Explicit LDM hash-log override (`None` = derived from `CParams`).
    pub ldm_hash_log: Option<NonZeroU8>,
    /// Explicit LDM bucket-size-log override (`None` = derived from `CParams`).
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    /// Explicit LDM minimum-match override (`None` = derived from `CParams`).
    pub ldm_min_match: Option<u32>,
    /// Explicit LDM hash-rate-log override (`None` = derived from `CParams`).
    pub ldm_hash_rate_log: Option<NonZeroU8>,
}

impl Default for FrameSettings<'_> {
    fn default() -> Self {
        Self {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: None,
            dictionary: None,
            dict_id: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
        }
    }
}

/// `header_magicbytes`: the effective emit-magic flag (`false` => no magic bytes).
const fn header_magicbytes(settings: &FrameSettings<'_>) -> bool {
    settings.magicbytes
}

/// Reference-window prefix for match-finding: raw dictionary bytes are inserted
/// verbatim (no magic framing); a prepared dictionary exposes the bytes after
/// its 8-byte magic+dictID header (the reference window; digested entropy tables
/// are not yet wired into the literal encoder and land with the decompress-side
/// completion in 4.2.8b).
/// Dictionary content size (raw prefix length) as used for parameter
/// derivation: a raw dictionary counts verbatim; a prepared full dictionary
/// counts its bytes after the 8-byte magic header.
pub(crate) fn dict_content_size(settings: &FrameSettings<'_>) -> u64 {
    match &settings.dictionary {
        Some(d) => dict_prefix(d).len() as u64,
        None => 0,
    }
}

/// dictId for the frame header: only full dictionaries (magic-carrying) emit
/// one. Raw dictionaries carry no dictId (C raw-dictionary framing).
const fn dict_id_for(settings: &FrameSettings<'_>) -> Option<NonZeroU32> {
    if !settings.include_dictid {
        return None;
    }
    if let Some(id) = settings.dict_id {
        return Some(id);
    }
    match &settings.dictionary {
        Some(DictState::Prepared(d)) if d.full_magic() => NonZeroU32::new(d.dict_id()),
        Some(DictState::DecoderPrepared(d)) if d.full_magic() => NonZeroU32::new(d.dict_id()),
        _ => None,
    }
}

/// Encodes `data` as a zstd frame with an explicit window-log override
/// (as set via `ZSTD_c_windowLog` in the C reference; 0 = C default).
pub(crate) fn encode_frame_with_window(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: Option<NonZeroU8>,
    magicbytes: bool,
    cancel: impl CancelCheck,
) -> Result<Vec<u8>, Error> {
    encode_frame_with_settings(
        data,
        with_checksum,
        level,
        window_log,
        &FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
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

struct BlockWork<'a, C: CancelCheck> {
    data: &'a [u8],
    window: &'a [u8],
    prefix_len: usize,
    block_size_max: usize,
    target: Option<usize>,
    sub_chunk_size: Option<NonZeroUsize>,
    job_last: bool,
    job_first: bool,
    fh_size: usize,
    params: super::params::CParams,
    shared: &'a mut FrameShared,
    workspace: &'a mut CompressWorkspace,
    out: &'a mut Vec<u8>,
    cancel: C,
    external_seqs: Option<&'a mut RawSeqStore>,
}

/// Target-cblock path: encodes one block through `target_cblock_encode_block`
/// (mirrors C `ZSTD_compressBlock_targetCBlockSize`). Sequences are built for
/// the same range as the plain path; the superblock helper writes the sub-block
/// stream into a fresh buffer and reports which carry-forward state to adopt.
/// Inputs for the targetCBlockSize path (mirrors C `ZSTD_compressBlock_targetCBlockSize`).
struct TargetBlockInput<'a> {
    window: &'a [u8],
    block_start: usize,
    block_end: usize,
    is_last_block: bool,
    first_block: bool,
    target: usize,
    params: super::params::CParams,
    shared: &'a mut FrameShared,
    workspace: &'a mut CompressWorkspace,
    block_size_max: usize,
    external_seqs: Option<&'a mut RawSeqStore>,
}

// Target-cblock path: encodes one block through `target_cblock_encode_block`
// (mirrors C `ZSTD_compressBlock_targetCBlockSize`). Sequences are built for
// the same range as the plain path; the superblock helper writes the sub-block
// stream into a fresh buffer and reports which carry-forward state to adopt.
fn encode_target_cblock_block(input: TargetBlockInput<'_>) -> Result<Vec<u8>, Error> {
    let TargetBlockInput {
        window,
        block_start,
        block_end,
        is_last_block,
        first_block,
        target,
        params,
        shared,
        workspace,
        block_size_max,
        external_seqs,
    } = input;
    let src = &window[block_start..block_end];
    if src.is_empty() {
        return Ok(encode_raw_block(src, is_last_block));
    }
    if src.len() < MIN_PRESKIP_SIZE {
        return Ok(encode_raw_block(src, is_last_block));
    }
    build_sequences(BlockPipelineCtx {
        frame: window,
        block_start,
        block_end,
        params,
        shared,
        workspace,
        max_block_size: block_size_max,
        external_seqs,
    })?;
    let mut store = SeqStore::new();
    store.sequences.clone_from(&shared.matcher.seqs);
    seq_to_codes(&mut store)?;
    let literals = &shared.matcher.literals_buf;
    let optimal_depth = params.strategy >= Strategy::BtUltra;
    let prev_huf_repeat_mode = shared
        .prev_huf
        .as_ref()
        .map_or(RepeatMode::None, |p| p.repeat_mode);
    let prev_huf = shared
        .prev_huf
        .as_ref()
        .map_or_else(HuffmanTable::default, |p| p.table.clone());
    let mut dst = Vec::new();
    let output = target_cblock_encode_block(TargetCblockCtx {
        src,
        store: &store,
        literals,
        flags: TargetCblockFlags {
            bss_compress: true,
            is_first_block: first_block,
            last_block: is_last_block,
        },
        target_cblock_size: target,
        prev_huf: &prev_huf,
        prev_huf_repeat_mode,
        prev_fse: &shared.fse,
        prev_rep: shared.prev_rep,
        strategy: params.strategy,
        literals_compression_disabled: false,
        optimal_depth,
        dst: &mut dst,
        dst_cap: usize::MAX,
        entropy_scratch: &mut workspace.entropy,
    })?;
    if output.confirmed {
        if output.fresh_huf {
            shared.prev_huf = Some(PrevHufTable {
                table: output.huf,
                repeat_mode: output.huf_repeat_mode,
            });
        }
        shared.fse = output.fse;
        shared.prev_rep = output.next_rep;
    }
    Ok(dst)
}

fn encode_blocks<C: CancelCheck>(work: &mut BlockWork<'_, C>) -> Result<(), Error> {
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
    let workspace = &mut *work.workspace;
    let out = &mut *work.out;
    let cancel = &work.cancel;
    let total = data.len();
    let sub_size = sub_chunk_size.map_or(usize::MAX, NonZeroUsize::get);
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
            let block_size = optimal.min(remaining_in_sub);
            let is_last_block = is_last_sub && sub_start + block_size == total && job_last;
            let block = if let Some(t) = target {
                encode_target_cblock_block(TargetBlockInput {
                    window,
                    block_start: prefix_len + sub_start,
                    block_end: prefix_len + sub_start + block_size,
                    is_last_block,
                    first_block,
                    target: t,
                    params,
                    shared,
                    workspace,
                    block_size_max,
                    external_seqs: work.external_seqs.as_deref_mut(),
                })?
            } else {
                encode_block(EncodeBlockCtx {
                    frame: window,
                    range: prefix_len + sub_start..prefix_len + sub_start + block_size,
                    last_block: is_last_block,
                    first_block,
                    params,
                    shared,
                    workspace,
                    max_block_size: block_size_max,
                    external_seqs: work.external_seqs.as_deref_mut(),
                })?
            };
            savings += block_size.cast_signed() - block.len().cast_signed();
            sub_block_bytes += block.len().cast_signed();
            first_block = false;
            out.extend_from_slice(&block);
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
    Ok(())
}

/// Inputs for the core frame-encoding worker: the data, the encoder's
/// frame settings, and the job-framing knobs (sub-chunk size, and whether
/// this is the job's first/last chunk, which governs header/checksum emission).
pub(crate) struct FrameCoreInput<'a, C: CancelCheck> {
    pub data: &'a [u8],
    pub with_checksum: bool,
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
    pub settings: &'a FrameSettings<'a>,
    pub cancel: C,
    pub sub_chunk_size: Option<NonZeroUsize>,
    pub job_last: bool,
    pub job_first: bool,
    /// Dictionary content size used to derive row parameters (0 = no dict).
    pub dict_size: u64,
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
    /// `AttachDict` path (C `ZSTD_resetCCtx_byAttachingCDict`): main finder
    /// searches only the input and a separate `CDict` finder searches the dict.
    attach_dict: bool,
    /// `CDict` parameters used for the separate dict finder, when attaching.
    dict_params: Option<super::params::CParams>,
}

/// Dictionary parameters: attachDict for opt/DFast small inputs (C
/// `ZSTD_resetCCtx_byAttachingCDict`), copy for large `BtOpt` inputs
/// (C `ZSTD_resetCCtx_byCopyingCDict`), otherwise the main params.
fn resolve_dict_params(
    params: super::params::CParams,
    data_len: usize,
    level: i32,
    dict_size: u64,
    window_log: Option<NonZeroU8>,
    settings: &FrameSettings<'_>,
) -> Result<(super::params::CParams, bool, Option<super::params::CParams>), Error> {
    let overrides = crate::compress::params::ParamOverrides {
        hash_log: settings.hash_log,
        chain_log: settings.chain_log,
        search_log: settings.search_log,
        min_match: settings.min_match,
        target_length: settings.target_length,
        ldm_hash_log: settings.ldm_hash_log,
        ldm_bucket_size_log: settings.ldm_bucket_size_log,
        ldm_min_match: settings.ldm_min_match,
        ldm_hash_rate_log: settings.ldm_hash_rate_log,
    };
    if matches!(settings.dictionary, Some(DictState::Raw(_)))
        && matches!(
            params.strategy,
            Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 | Strategy::DFast
        )
        && data_len as u64 <= attach_dict_cutoff(params.strategy)
    {
        let dict_params =
            cdict_params_for_level(level, dict_size, window_log, settings.strategy, overrides)?;
        let main = attach_main_params_for_level(
            level,
            data_len as u64,
            dict_size,
            window_log,
            settings.strategy,
            overrides,
        )?;
        return Ok((main, true, Some(dict_params)));
    }
    if params.strategy == Strategy::BtOpt
        && matches!(settings.dictionary, Some(DictState::Raw(_)))
        && data_len as u64 > 32 * 1024
    {
        let mut cdict =
            cdict_params_for_level(level, dict_size, window_log, settings.strategy, overrides)?;
        cdict.window_log = params.window_log;
        return Ok((cdict, false, None));
    }
    // `DFast` above the attach cutoff but inside the CDict range
    // (`ZSTD_compressBegin_internal`: pledged < 128 KiB or < dict*6):
    // C copies the CDict into the CCtx (`ZSTD_resetCCtx_byCopyingCDict`),
    // so the matchfinder uses CDict hash/chain/min-match, with the
    // window restored from the pre-copy parameters.
    if params.strategy == Strategy::DFast
        && matches!(settings.dictionary, Some(DictState::Raw(_)))
        && data_len as u64 > attach_dict_cutoff(params.strategy)
        && ((data_len as u64) < 128 * 1024 || (data_len as u64) < dict_size.saturating_mul(6))
    {
        let mut cdict =
            cdict_params_for_level(level, dict_size, window_log, settings.strategy, overrides)?;
        cdict.window_log = params.window_log;
        return Ok((cdict, false, None));
    }
    Ok((params, false, None))
}

/// Determination stage: derives params, header and fhSize from the input.
fn resolve_header<C: CancelCheck>(input: &FrameCoreInput<'_, C>) -> Result<ResolvedFrame, Error> {
    let data = input.data;
    let settings = input.settings;
    let mut params = params_for_level_and_size(
        input.level,
        data.len() as u64,
        input.window_log,
        None,
        input.dict_size,
        crate::compress::params::ParamOverrides {
            hash_log: settings.hash_log,
            chain_log: settings.chain_log,
            search_log: settings.search_log,
            min_match: settings.min_match,
            target_length: settings.target_length,
            ldm_hash_log: settings.ldm_hash_log,
            ldm_bucket_size_log: settings.ldm_bucket_size_log,
            ldm_min_match: settings.ldm_min_match,
            ldm_hash_rate_log: settings.ldm_hash_rate_log,
        },
    )?;
    if let Some(strategy) = settings.strategy {
        params.strategy = strategy;
        // Re-derive the strategy-dependent knobs (cycle_log, hash_log, search_log
        // clamp) for the overridden strategy so they match the C reference, whose
        // ZSTD_c_strategy is applied before ZSTD_adjustCParams.
        let r_size = if data.is_empty() {
            u64::MAX
        } else {
            data.len() as u64
        };
        params = adjust_cparams(clamp_params(params), r_size, input.dict_size);
    }
    let (params, attach_dict, dict_params) = resolve_dict_params(
        params,
        data.len(),
        input.level,
        input.dict_size,
        input.window_log,
        settings,
    )?;
    let prefix: &[u8] = match &settings.dictionary {
        Some(d) => dict_prefix(d),
        None => &[],
    };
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
    let window_size = 1u64 << params.window_log.get();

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
    let target = settings.target_cblock_size.map(|t| t.get() as usize);
    Ok(ResolvedFrame {
        header,
        fh_size,
        params,
        prefix_len,
        block_size_max,
        target,
        full,
        attach_dict,
        dict_params,
    })
}

/// Execution stage: dispatches the block loop into `out` and appends the
/// trailing empty raw block for empty frames. `out` is cleared by the caller.
fn run<C: CancelCheck>(
    input: FrameCoreInput<'_, C>,
    resolved: &ResolvedFrame,
    workspace: &mut CompressWorkspace,
    out: &mut Vec<u8>,
    external_seqs: Option<&mut RawSeqStore>,
) -> Result<(), Error> {
    let FrameCoreInput {
        data,
        settings,
        sub_chunk_size,
        job_last,
        job_first,
        cancel,
        ..
    } = input;
    let window: &[u8] = if resolved.full.is_empty() {
        data
    } else {
        &resolved.full
    };
    let prefix_len = resolved.prefix_len;
    let rep = if job_first { REP_START } else { [0, 0, 0] };
    // C `ZSTD_reset_matchState` advances the row hash salt only when the
    // row matchfinder is used for this job, from the previous salt and
    // the accumulated entropy; the entropy itself is never cleared.
    let row_enabled = resolve_row_match_finder(
        None,
        resolved.params.strategy,
        u32::from(resolved.params.window_log.get()),
    );
    let row_hash_salt = if row_enabled {
        advance_hash_salt(workspace.row_hash_salt, workspace.row_hash_salt_entropy)
    } else {
        workspace.row_hash_salt
    };
    let mut shared = FrameShared {
        prefix_len,
        attach_dict: resolved.attach_dict,
        dict_params: resolved.dict_params,
        dict_prefix: job_first && prefix_len > 0,
        enable_ldm: settings.enable_ldm,
        prev_rep: rep,
        ldm_rep: rep,
        ldm_next_to_update: prefix_len,
        row_rep: rep,
        row_next_to_update: prefix_len,
        row_hash_salt,
        row_hash_salt_entropy: workspace.row_hash_salt_entropy,
        ldm_overrides: crate::compress::params::LdmOverrides {
            hash_log: settings.ldm_hash_log,
            bucket_size_log: settings.ldm_bucket_size_log,
            min_match: settings.ldm_min_match,
            hash_rate_log: settings.ldm_hash_rate_log,
        },
        ..FrameShared::default()
    };
    let mut work = BlockWork {
        data,
        window,
        prefix_len: resolved.prefix_len,
        block_size_max: resolved.block_size_max,
        target: resolved.target,
        sub_chunk_size,
        job_last,
        job_first,
        fh_size: resolved.fh_size,
        params: resolved.params,
        shared: &mut shared,
        workspace,
        out: &mut *out,
        cancel,
        external_seqs,
    };
    encode_blocks(&mut work)?;
    drop(work);
    // Persist the advanced salt and the accumulated entropy for the next
    // job on this `CCtx` (reused workspace), as in C `matchState`.
    workspace.row_hash_salt = shared.row_hash_salt;
    workspace.row_hash_salt_entropy = shared.row_hash_salt_entropy;
    if out.is_empty() {
        // C reference: an empty frame emits a single last empty raw block
        // (ZSTD_writeEpilogue).
        out.extend_from_slice(&encode_raw_block(&[], true));
    }
    Ok(())
}

/// Core frame encoding: computes the header and writes blocks into `out`
/// (cleared by the caller). Returns the header.
fn encode_frame_core<C: CancelCheck>(
    input: FrameCoreInput<'_, C>,
    workspace: &mut CompressWorkspace,
    out: &mut Vec<u8>,
    external_seqs: Option<&mut RawSeqStore>,
) -> Result<FrameHeader, Error> {
    if input.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let resolved = resolve_header(&input)?;
    run(input, &resolved, workspace, out, external_seqs)?;
    Ok(resolved.header)
}

/// Assembles a frame into `destination`, returning the number of bytes written.
fn assemble_frame(
    header: &FrameHeader,
    blocks: &[u8],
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
    destination.write_bytes(pos, blocks)?;
    pos += blocks.len();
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
    window_log: Option<NonZeroU8>,
    settings: &FrameSettings<'_>,
    cancel: impl CancelCheck,
) -> Result<Vec<u8>, Error> {
    let mut workspace = CompressWorkspace::new();
    workspace.clear();
    let mut blocks = Vec::new();
    let header = encode_frame_core(
        FrameCoreInput {
            data,
            with_checksum,
            level,
            window_log,
            settings,
            cancel,
            sub_chunk_size: None,
            job_last: true,
            job_first: true,
            dict_size: dict_content_size(settings),
        },
        &mut workspace,
        &mut blocks,
        None,
    )?;
    let mut buf = vec![0u8; crate::compress_bound(data.len())?];
    let n = assemble_frame(&header, &blocks, settings, data, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Inputs for a single MT job's block-encoding worker: the chunk and its
/// raw overlap prefix, the encoder settings, and the sub-chunk/job framing
/// knobs.
pub(crate) struct JobBlocksInput<'a, C: CancelCheck> {
    pub data: &'a [u8],
    pub prefix: &'a [u8],
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
    pub sub_chunk_size: Option<NonZeroUsize>,
    pub job_last: bool,
    pub job_first: bool,
    pub cancel: C,
    pub strategy: Option<Strategy>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub hash_log: Option<NonZeroU8>,
    pub chain_log: Option<NonZeroU8>,
    pub search_log: Option<NonZeroU8>,
    pub min_match: Option<crate::compress::params::MinMatch>,
    pub target_length: Option<u32>,
    pub ldm_hash_log: Option<NonZeroU8>,
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    pub ldm_min_match: Option<u32>,
    pub ldm_hash_rate_log: Option<NonZeroU8>,
    /// Pre-computed per-job LDM sequence store (MT path): when set, the worker
    /// consumes this store instead of generating sequences internally.
    pub external_seqs: Option<&'a mut RawSeqStore>,
    /// The job's `CCtx` row hash-salt state before its `compressBegin`
    /// advance (MT salt pool entry for this job; a fresh `CCtx` is
    /// `(0, 0)`).
    pub row_hash_salt: u64,
    /// The job's accumulated row hash-salt entropy before its
    /// `compressBegin` advance.
    pub row_hash_salt_entropy: u32,
}

/// Encodes the blocks/frame of `data` into `out` (cleared by the caller).
/// Returns the header. Both the single-threaded and MT paths share this code.
pub(crate) fn encode_frame_into_out<C: CancelCheck>(
    input: FrameCoreInput<'_, C>,
    workspace: &mut CompressWorkspace,
    blocks_scratch: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    workspace.clear();
    blocks_scratch.clear();
    let settings = input.settings;
    let data = input.data;
    let header = encode_frame_core(input, workspace, blocks_scratch, None)?;
    out.clear();
    let n = assemble_frame(&header, blocks_scratch, settings, data, out)?;
    out.truncate(n);
    Ok(())
}

/// Encodes the blocks/frame of a single MT job into `out` (cleared by the caller).
pub(crate) fn encode_job_blocks_into_out<C: CancelCheck>(
    input: JobBlocksInput<'_, C>,
    workspace: &mut CompressWorkspace,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let JobBlocksInput {
        data,
        prefix,
        level,
        window_log,
        sub_chunk_size,
        job_last,
        job_first,
        cancel,
        strategy,
        target_cblock_size,
        hash_log,
        chain_log,
        search_log,
        min_match,
        target_length,
        ldm_hash_log,
        ldm_bucket_size_log,
        ldm_min_match,
        ldm_hash_rate_log,
        external_seqs,
        row_hash_salt,
        row_hash_salt_entropy,
    } = input;
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: None,
        dictionary: Some(DictState::Raw(Cow::Borrowed(prefix))),
        include_dictid: true,
        enable_ldm: Some(false),
        target_cblock_size,
        dict_id: None,
        strategy,
        hash_log,
        chain_log,
        search_log,
        min_match,
        target_length,
        ldm_hash_log,
        ldm_bucket_size_log,
        ldm_min_match,
        ldm_hash_rate_log,
    };
    out.clear();
    workspace.clear();
    // Seed the job's `CCtx` salt/entropy from the MT salt pool entry for
    // this job (a fresh `CCtx` is `(0, 0)`); `run()` advances it on
    // `compressBegin` and leaves the updated state in the workspace.
    workspace.row_hash_salt = row_hash_salt;
    workspace.row_hash_salt_entropy = row_hash_salt_entropy;
    let _header = encode_frame_core(
        FrameCoreInput {
            data,
            with_checksum: false,
            level,
            window_log,
            settings: &settings,
            cancel,
            sub_chunk_size,
            job_last,
            job_first,
            // MT jobs derive their parameters from the job chunk, not from
            // the prefix/dictionary bytes (C reference: noAttachDict mode).
            dict_size: 0,
        },
        workspace,
        out,
        external_seqs,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelFlag;
    use crate::compress::params::ParamOverrides;
    use crate::decompress::frame::{DecompressInput, decompress_frame_with_dict};
    use crate::dict::EncoderDictionary;
    use crate::format::header::parse::parse_header;
    use crate::test_util::{no_dict_settings, prepared_dict_settings, raw_dict_settings};
    use crate::workspace::DecompressWorkspace;
    use std::assert_matches;

    #[test]
    fn magicless_frame_omits_magic_bytes_and_parses_as_header() {
        let data = b"hello world";
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: false,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame =
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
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
            magicbytes: true,
            ..settings.clone()
        };
        let magic_frame =
            encode_frame_with_settings(data, false, 3, None, &magic_settings, NeverCancelled)
                .unwrap();
        assert_eq!(frame.len() + MAGIC.len(), magic_frame.len());
        assert!(magic_frame.starts_with(&MAGIC));
        // Round-trip is not supported here: the decompress core requires magic
        // bytes (parsing magicless frames is a separate task).
    }

    #[test]
    fn single_segment_empty_frame_roundtrip() {
        let frame = encode_frame(&[], false, 3).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, []);
    }

    #[test]
    fn reused_workspace_advances_row_hash_salt_on_second_frame() {
        use crate::compress::strategy::greedy_row::{FIRST_HASH_SALT, advance_hash_salt};
        let data = crate::compress::parity_fixtures::fill_deterministic(65536);
        let mut settings = no_dict_settings(&data);
        settings.strategy = Some(Strategy::Greedy);
        let mut workspace = CompressWorkspace::new();
        let mut blocks = Vec::new();
        let mut out = Vec::new();
        let make_input = || FrameCoreInput {
            data: &data,
            with_checksum: false,
            level: 5,
            window_log: Some(NonZeroU8::new(17).unwrap()),
            settings: &settings,
            dict_size: 0,
            cancel: NeverCancelled,
            sub_chunk_size: None,
            job_last: true,
            job_first: true,
        };
        encode_frame_into_out(make_input(), &mut workspace, &mut blocks, &mut out).unwrap();
        assert_eq!(workspace.row_hash_salt, FIRST_HASH_SALT);
        assert_ne!(workspace.row_hash_salt_entropy, 0);
        let entropy_after_first = workspace.row_hash_salt_entropy;
        let first_frame = out.clone();
        encode_frame_into_out(make_input(), &mut workspace, &mut blocks, &mut out).unwrap();
        assert_eq!(
            workspace.row_hash_salt,
            advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
        );
        assert_ne!(workspace.row_hash_salt_entropy, entropy_after_first);
        assert_eq!(
            crate::test_util::decompress_golden(&first_frame, None),
            data
        );
        assert_eq!(crate::test_util::decompress_golden(&out, None), data);
    }

    #[test]
    fn single_segment_small_frame_roundtrips_and_is_checksummed() {
        let data = b"hello world";
        let frame = encode_frame(data, true, 3).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn single_segment_empty_frame_with_checksum() {
        let frame = encode_frame(&[], true, 3).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, []);
    }

    #[test]
    fn prepared_full_dict_frame_emits_dict_id_and_roundtrips() {
        use crate::decompress::frame::{DecompressInput, decompress_frame_with_dict};
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: Some(11),
            dictionary: Some(DictState::Prepared(&dict)),
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let data = b"hello world";
        let frame =
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
        let out = crate::test_util::decompress_golden(
            &frame,
            Some(NonZeroU32::new(0x1234_5678).unwrap()),
        );
        assert_eq!(out, data);

        let mut out2 = Vec::new();
        assert_matches!(
            decompress_frame_with_dict(
                DecompressInput {
                    data: &frame,
                    out: &mut out2,
                    expected_dict_id: NonZeroU32::new(0x0000_0001),
                    dict: None,
                    window_log_max: None,
                    magicbytes: None,
                    cancel: NeverCancelled,
                },
                &mut DecompressWorkspace::new(),
            ),
            Err(Error::InvalidHeader)
        );

        let mut out3 = Vec::new();
        decompress_frame_with_dict(
            DecompressInput {
                data: &frame,
                out: &mut out3,
                expected_dict_id: None,
                dict: None,
                window_log_max: None,
                magicbytes: None,
                cancel: NeverCancelled,
            },
            &mut DecompressWorkspace::new(),
        )
        .unwrap();
        assert_eq!(out3, data);

        settings.dictionary = Some(DictState::Raw(Cow::Borrowed(b"raw")));
        let frame =
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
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
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
        // The data is identical to the dictionary prefix, so the frame should be
        // much smaller than the raw block encoding (3-byte header + data).
        let no_dict = encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &no_dict_settings(data),
            NeverCancelled,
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
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, NonZeroU32::new(0x7777_7777));
        // Compress-side only (4.2.8b decompress core pending): the frame parses
        // and is smaller than a no-dictionary frame (dict content matched).
        let no_dict = encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &no_dict_settings(data),
            NeverCancelled,
        )
        .unwrap();
        assert!(frame.len() < no_dict.len());
    }

    #[test]
    fn rle_only_frame_roundtrip() {
        let data = vec![0xAA; 300];
        let frame = encode_frame(&data, false, 3).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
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
        let out = crate::test_util::decompress_golden(&frame, None);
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
        let out = crate::test_util::decompress_golden(&frame, None);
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
        let flag = CancelFlag::default();
        flag.cancel();
        let settings = no_dict_settings(&data);
        let result = encode_frame_with_settings(&data, false, 3, None, &settings, flag);
        assert_matches!(result, Err(Error::Cancelled));
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn never_flag_encodes_multi_block_frame_normally() {
        let data = multi_block_data();
        let settings = no_dict_settings(&data);
        let frame =
            encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn target_cblock_size_single_outer_block() {
        // The target cblock size budgets sub-blocks inside an outer block; the
        // outer layout is unchanged (a 100 KB block at level 3 still emits a
        // single outer block). Sub-block splitting is only visible inside the
        // compressed body, so this asserts the round-trip plus the outer shape.
        let mut data = vec![0u8; 100_000];
        for (i, b) in data.iter_mut().enumerate() {
            *b = u8::try_from(i % 251).unwrap();
        }
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: NonZeroU32::new(1024),
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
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
        assert_eq!(
            blocks, 1,
            "target_cblock_size must not change the outer layout"
        );
        let out = crate::test_util::decompress_golden(&frame, None);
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

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encode_frame_with_custom_block_size_max_roundtrips() {
        let data = vec![0xAB; 200_000usize];
        let settings = FrameSettings {
            magicbytes: true,
            content_size: Some(200_000),
            dictionary: None,
            block_size_max: 65_536,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame =
            encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn single_segment_requires_content_size_flag() {
        // C reference: singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize.
        // windowLog 10 (1024) >= data (100 bytes), but no content-size flag: not single-segment.
        let data = vec![0xAA; 100];
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            content_size: None,
            magicbytes: true,
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::MIN),
            &settings,
            NeverCancelled,
        )
        .unwrap();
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
            magicbytes: true,
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::MIN),
            &settings,
            NeverCancelled,
        )
        .unwrap();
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
            magicbytes: true,
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        };
        let frame = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::MIN),
            &settings,
            NeverCancelled,
        )
        .unwrap();
        let parsed = parse_header(&frame[4..]).unwrap().0;
        assert!(!parsed.single_segment);
        assert_eq!(parsed.content_size, Some(3000));
    }

    #[test]
    fn strategy_override_re_runs_adjust_and_changes_output() {
        let data = vec![0x5Au8; 131_072];
        let default_settings = no_dict_settings(&data);
        let mut override_settings = default_settings.clone();
        override_settings.strategy = Some(Strategy::BtUltra2);
        let default_frame =
            encode_frame_with_settings(&data, false, 3, None, &default_settings, NeverCancelled)
                .unwrap();
        let override_frame =
            encode_frame_with_settings(&data, false, 3, None, &override_settings, NeverCancelled)
                .unwrap();
        assert_ne!(
            default_frame, override_frame,
            "strategy override must change the emitted frame"
        );
        let mut decompressed = Vec::new();
        decompress_frame_with_dict(
            DecompressInput {
                data: &override_frame,
                out: &mut decompressed,
                expected_dict_id: None,
                dict: None,
                window_log_max: None,
                magicbytes: None,
                cancel: NeverCancelled,
            },
            &mut DecompressWorkspace::new(),
        )
        .unwrap();
        assert_eq!(decompressed, data);
    }

    #[test]
    fn strategy_override_leaves_default_params_untouched() {
        // Re-running adjust_cparams for the unchanged strategy must be a no-op
        // (it is already run inside params_for_level_and_size).
        let base = params_for_level_and_size(3, 131_072, None, None, 0, ParamOverrides::default())
            .unwrap();
        let re = adjust_cparams(clamp_params(base), 131_072, 0);
        assert_eq!(re, base);
    }

    fn targetcblock_fixture_path(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/mt")
            .join(name)
    }

    fn plain_targetcblock_settings(data_len: usize) -> FrameSettings<'static> {
        FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: Some(data_len as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: NonZeroU32::new(65536),
            dict_id: None,
            strategy: None,
            ..Default::default()
        }
    }

    #[test]
    fn single_thread_target_cblock_byte_exact() {
        // Fixture: reference C plain single-thread (nbWorkers=0) encode of one fresh
        // 1536 KiB SplitMix64 0x5EED fill with targetCBlockSize=65536
        // (target/gen-targetcblock-fixtures.sh).
        use rand_core::SeedableRng;
        use rand_xoshiro::SplitMix64;
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let data = crate::compress::parity_fixtures::fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(targetcblock_fixture_path(
            "mt-single-thread-targetcblock-l3-w17-t0.zst",
        ))
        .unwrap();
        let settings = plain_targetcblock_settings(data.len());
        let frame = encode_frame_with_settings(
            &data,
            false,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            &settings,
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(frame, golden);
    }

    #[test]
    fn empty_input_target_cblock_byte_exact() {
        // Fixture: reference C plain single-thread (nbWorkers=0) empty-input encode
        // with targetCBlockSize=65536 (target/gen-targetcblock-fixtures.sh).
        let data: &[u8] = &[];
        let golden = std::fs::read(targetcblock_fixture_path(
            "mt-single-thread-targetcblock-empty-l3-w17-t0.zst",
        ))
        .unwrap();
        let settings = plain_targetcblock_settings(0);
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            &settings,
            NeverCancelled,
        )
        .unwrap();
        assert_eq!(frame, golden);
    }
}
