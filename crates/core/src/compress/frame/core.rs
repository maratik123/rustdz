// Frame encoding core: block encoding and frame assembly.

use crate::cancel::CancelCheck;
use crate::dict::state::DictState;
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

use super::block_loop::run;
use super::settings::{FrameSettings, dict_content_size, header_magicbytes, resolve_header};
use crate::compress::block::{
    BlockPipelineCtx, EncodeBlockCtx, FrameShared, MIN_PRESKIP_SIZE, TargetCblockCtx,
    TargetCblockFlags, build_sequences, confirm_entropy_state, encode_block, encode_raw_block,
    target_cblock_encode_block,
};
use crate::compress::huffman::HuffmanTable;
use crate::compress::ldm::RawSeqStore;
use crate::compress::sequences::{RepeatMode, SeqStore, seq_to_codes};
use crate::compress::split_plan::optimal_block_size;
use crate::workspace::CompressWorkspace;

pub(crate) struct BlockWork<'a, C: CancelCheck> {
    pub(crate) window: &'a [u8],
    pub(crate) prefix_len: usize,
    pub(crate) block_size_max: usize,
    pub(crate) target: Option<usize>,
    pub(crate) sub_chunk_size: Option<NonZeroUsize>,
    pub(crate) job_last: bool,
    pub(crate) job_first: bool,
    pub(crate) fh_size: usize,
    pub(crate) params: crate::compress::params::CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) cancel: C,
    pub(crate) external_seqs: Option<&'a mut RawSeqStore>,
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
    params: crate::compress::params::CParams,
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
        confirm_entropy_state(
            shared,
            if output.fresh_huf {
                Some(output.huf)
            } else {
                None
            },
            output.huf_repeat_mode,
            Some(output.fse),
        );
        shared.prev_rep = output.next_rep;
    }
    Ok(dst)
}

/// Inputs for one load (one `inBuff` chunk) of [`encode_load_chunk`]: the
/// window/prefix/block-cap/target/params, the mutable frame state, and the
/// load range/flags plus the buffered `inBuff` state.
pub(crate) struct LoadChunkInput<'a, C: CancelCheck> {
    pub(crate) window: &'a [u8],
    pub(crate) prefix_len: usize,
    pub(crate) block_size_max: usize,
    pub(crate) target: Option<usize>,
    pub(crate) params: crate::compress::params::CParams,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) workspace: &'a mut CompressWorkspace,
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) cancel: &'a C,
    pub(crate) external_seqs: Option<&'a mut RawSeqStore>,
    pub(crate) load_start: usize,
    pub(crate) load_end: usize,
    pub(crate) is_last: bool,
    pub(crate) first_block: &'a mut bool,
    pub(crate) savings: &'a mut isize,
    pub(crate) buffered: bool,
    pub(crate) in_buff_pos: &'a mut usize,
    pub(crate) in_buff_wrap_next: &'a mut bool,
}

/// Encodes one load (one `inBuff` chunk) into `out`: the `optimal_block_size`
/// loop over `load_start..load_end` (data offsets, `window` = prefix+data).
/// `savings` and `first_block` persist across loads; `last_block` is set
/// only on the final block of a load when `is_last`. Returns block bytes
/// written (excluding any header). The whole-window `encode_blocks` driver
/// calls this per sub-chunk; the incremental compressor calls it per load.
pub(crate) fn encode_load_chunk<C: CancelCheck>(
    mut input: LoadChunkInput<'_, C>,
) -> Result<isize, Error> {
    let mut sub_start = input.load_start;
    let mut sub_block_bytes = 0isize;
    let in_buff_size = (1usize << input.params.window_log.get()) + input.block_size_max;
    // Once `in_buff_pos` resets inside a last-chunk load, C takes the direct
    // `e_end` shortcut: the remaining sub-blocks share one `window_update`,
    // so only the first one after the reset is a wrap; the rest are contiguous.
    let mut direct_mode = false;
    let mut direct_first_done = false;
    while sub_start < input.load_end {
        if input.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // Buffered `inBuff` wrap: when the previous block reset `in_buff_pos`,
        // this block starts a non-contiguous segment (C `dictLimit` jump).
        input.shared.in_buff_wrap = if direct_mode {
            !direct_first_done
        } else {
            input.buffered && *input.in_buff_wrap_next
        };
        if direct_mode {
            direct_first_done = true;
        }
        let remaining_in_sub = input.load_end - sub_start;
        let optimal = optimal_block_size(
            &input.window[input.prefix_len + sub_start..input.prefix_len + input.load_end],
            input.block_size_max,
            input.params.strategy,
            *input.savings,
            0,
        )?;
        let block_size = optimal.min(remaining_in_sub);
        let is_last_block = input.is_last && sub_start + block_size == input.load_end;
        let block = if let Some(t) = input.target {
            encode_target_cblock_block(TargetBlockInput {
                window: input.window,
                block_start: input.prefix_len + sub_start,
                block_end: input.prefix_len + sub_start + block_size,
                is_last_block,
                first_block: *input.first_block,
                target: t,
                params: input.params,
                shared: input.shared,
                workspace: input.workspace,
                block_size_max: input.block_size_max,
                external_seqs: input.external_seqs.as_deref_mut(),
            })?
        } else {
            encode_block(EncodeBlockCtx {
                frame: input.window,
                range: input.prefix_len + sub_start..input.prefix_len + sub_start + block_size,
                last_block: is_last_block,
                first_block: *input.first_block,
                params: input.params,
                shared: input.shared,
                workspace: input.workspace,
                max_block_size: input.block_size_max,
                external_seqs: input.external_seqs.as_deref_mut(),
            })?
        };
        *input.savings += block_size.cast_signed() - block.len().cast_signed();
        sub_block_bytes += block.len().cast_signed();
        *input.first_block = false;
        input.out.extend_from_slice(&block);
        sub_start += block_size;
        if input.buffered {
            *input.in_buff_pos += block_size;
            if *input.in_buff_pos + input.block_size_max > in_buff_size {
                *input.in_buff_pos = 0;
                *input.in_buff_wrap_next = true;
                if input.is_last && !direct_mode {
                    direct_mode = true;
                    direct_first_done = false;
                }
            } else {
                *input.in_buff_wrap_next = false;
            }
        }
    }
    Ok(sub_block_bytes)
}

pub(crate) fn encode_blocks<C: CancelCheck>(work: &mut BlockWork<'_, C>) -> Result<(), Error> {
    let window = work.window;
    let prefix_len = work.prefix_len;
    let block_size_max = work.block_size_max;
    let target = work.target;
    let sub_chunk_size = work.sub_chunk_size;
    let job_last = work.job_last;
    let job_first = work.job_first;
    let fh_size = work.fh_size;
    let params = work.params;
    // `window` is the prefix followed by `data`, so `data` starts at `prefix_len`.
    let total = window.len() - prefix_len;
    let sub_size = sub_chunk_size.map_or(usize::MAX, NonZeroUsize::get);
    let mut base = 0usize;
    let mut first_block = true;
    let mut produced = 0isize;
    let mut consumed = 0isize;
    while base < total {
        if work.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let sub_end = (base + sub_size).min(total);
        let is_last = sub_end == total && job_last;
        let mut savings = consumed - produced;
        let sub_block_bytes = encode_load_chunk(LoadChunkInput {
            window,
            prefix_len,
            block_size_max,
            target,
            params,
            shared: &mut *work.shared,
            workspace: &mut *work.workspace,
            out: &mut *work.out,
            cancel: &work.cancel,
            external_seqs: work.external_seqs.as_deref_mut(),
            load_start: base,
            load_end: sub_end,
            is_last,
            first_block: &mut first_block,
            savings: &mut savings,
            buffered: false,
            in_buff_pos: &mut 0usize,
            in_buff_wrap_next: &mut false,
        })?;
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
    pub(crate) data: &'a [u8],
    pub(crate) with_checksum: bool,
    pub(crate) level: i32,
    pub(crate) window_log: Option<NonZeroU8>,
    pub(crate) settings: &'a FrameSettings<'a>,
    pub(crate) cancel: C,
    pub(crate) sub_chunk_size: Option<NonZeroUsize>,
    pub(crate) job_last: bool,
    pub(crate) job_first: bool,
    /// Dictionary content size used to derive row parameters (0 = no dict).
    pub(crate) dict_size: u64,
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

/// Writes the frame header (magic + descriptor) once into `out`, appending.
/// Returns the bytes written. The incremental compressor calls this before
/// the first block (or before the epilogue for an empty frame).
pub(crate) fn write_frame_header_once(
    header: &FrameHeader,
    settings: &FrameSettings<'_>,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
    let start = out.len();
    if header_magicbytes(settings) {
        out.extend_from_slice(&MAGIC);
    }
    write_header(header, out)?;
    Ok(out.len() - start)
}

/// Writes the frame epilogue into `out`: an empty last raw block iff no block
/// was marked last (`!ended`), then the 4-byte checksum iff `checksum` is
/// `Some`. Returns the bytes written. The whole-frame path passes `ended`
/// from the presence of blocks (`run` already appended an empty last block
/// for empty frames); the incremental path tracks it per load.
pub(crate) fn write_epilogue(ended: bool, checksum: Option<u32>, out: &mut Vec<u8>) -> usize {
    let start = out.len();
    if !ended {
        out.extend_from_slice(&encode_raw_block(&[], true));
    }
    if let Some(value) = checksum {
        write_checksum(value, out);
    }
    out.len() - start
}

/// Assembles a frame into `destination`, returning the number of bytes written.
fn assemble_frame(
    header: &FrameHeader,
    blocks: &[u8],
    settings: &FrameSettings<'_>,
    data: &[u8],
    destination: &mut (impl WriteBuf + ?Sized),
) -> Result<usize, Error> {
    let mut header_buf = Vec::new();
    let header_len = write_frame_header_once(header, settings, &mut header_buf)?;
    destination.write_bytes(0, &header_buf)?;
    let mut pos = header_len;
    destination.write_bytes(pos, blocks)?;
    pos += blocks.len();
    let mut epilogue = Vec::new();
    let n = write_epilogue(
        !blocks.is_empty(),
        if header.checksum {
            Some(checksum(data))
        } else {
            None
        },
        &mut epilogue,
    );
    destination.write_bytes(pos, &epilogue)?;
    pos += n;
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
    encode_frame_with_settings_with_workspace(
        data,
        with_checksum,
        level,
        window_log,
        settings,
        &mut workspace,
        cancel,
    )
}

/// Encodes `data` as a zstd frame with explicit extra settings, reusing
/// `workspace`. `clear()` preserves the persisted row hash-salt state, so
/// a reused workspace advances it on each frame (as in C `CCtx`).
pub(crate) fn encode_frame_with_settings_with_workspace(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: Option<NonZeroU8>,
    settings: &FrameSettings<'_>,
    workspace: &mut CompressWorkspace,
    cancel: impl CancelCheck,
) -> Result<Vec<u8>, Error> {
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
        workspace,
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
    pub(crate) data: &'a [u8],
    pub(crate) prefix: &'a [u8],
    pub(crate) level: i32,
    pub(crate) window_log: Option<NonZeroU8>,
    pub(crate) sub_chunk_size: Option<NonZeroUsize>,
    pub(crate) job_last: bool,
    pub(crate) job_first: bool,
    pub(crate) cancel: C,
    pub(crate) strategy: Option<Strategy>,
    pub(crate) target_cblock_size: Option<NonZeroU32>,
    pub(crate) hash_log: Option<NonZeroU8>,
    pub(crate) chain_log: Option<NonZeroU8>,
    pub(crate) search_log: Option<NonZeroU8>,
    pub(crate) min_match: Option<crate::compress::params::MinMatch>,
    pub(crate) target_length: Option<u32>,
    pub(crate) ldm_hash_log: Option<NonZeroU8>,
    pub(crate) ldm_bucket_size_log: Option<NonZeroU8>,
    pub(crate) ldm_min_match: Option<u32>,
    pub(crate) ldm_hash_rate_log: Option<NonZeroU8>,
    /// Resolved `maxBlockSize` for this job (`0` already resolved to
    /// `DEFAULT_MAX_BLOCK_SIZE` by `BuiltJobs`); `resolve_header_init`
    /// still applies `MIN(cap, window)`.
    pub(crate) max_block_size: u32,
    /// Pre-computed per-job LDM sequence store (MT path): when set, the worker
    /// consumes this store instead of generating sequences internally.
    pub(crate) external_seqs: Option<&'a mut RawSeqStore>,
    /// The job's `CCtx` row hash-salt state before its `compressBegin`
    /// advance (MT salt pool entry for this job; a fresh `CCtx` is
    /// `(0, 0)`).
    pub(crate) row_hash_salt: u64,
    /// The job's accumulated row hash-salt entropy before its
    /// `compressBegin` advance.
    pub(crate) row_hash_salt_entropy: u32,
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
        max_block_size,
        external_seqs,
        row_hash_salt,
        row_hash_salt_entropy,
    } = input;
    let settings = FrameSettings {
        block_size_max: max_block_size as usize,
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
