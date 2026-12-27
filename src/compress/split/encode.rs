use super::super::block::{
    EncodeBodyCtx, EncodedLiteralSection, FrameShared, PrevHufTable, RLE_MAX_LENGTH,
    block_header_bytes, encode_compressed_body, encode_raw_block, encode_rle_block, min_gain,
};
use super::super::params::CParams;
use super::super::sequences::{
    CompressSeq, RepeatMode, demote_offcode_repeat_mode, resolve_repcode_to_raw_offset, update_rep,
};
use super::estimate::{
    count_seq_store_literals_bytes, count_seq_store_match_bytes, derive_block_splits,
    literal_offsets, literals_slice,
};
use crate::common::{REP_START_LEN, RepStartType};
use crate::error::Error;
use crate::workspace::{BlockScratch, EntropyScratch, SequenceScratch};

pub(crate) struct SplitBlockInput<'a> {
    pub(crate) frame: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) last_block: bool,
    pub(crate) first_block: bool,
    pub(crate) params: CParams,
}

fn make_partition_block(
    section: &EncodedLiteralSection,
    body: &[u8],
    last_block: bool,
) -> Result<Vec<u8>, Error> {
    // Compressed only: callers emit raw/RLE blocks before calling this, mirroring
    // C `ZSTD_compressSeqStore_singleBlock` (0 -> raw, 1 -> RLE, else compressed).
    let mut out = block_header_bytes(
        last_block,
        2,
        u32::try_from(section.size).map_err(|_| Error::InvalidBlock)?,
    );
    out.extend_from_slice(body);
    Ok(out)
}

fn carry_forward_fse(section: &EncodedLiteralSection, shared: &mut FrameShared) {
    // C reference: entropy tables (prevCBlock/nextCBlock) are confirmed whenever
    // the partition produced a non-empty entropy section (`cSeqsSize != 0`),
    // regardless of the minGain-based size comparison.
    if let Some(next) = section.next_fse.clone() {
        shared.fse = next;
    }
    // C reference shared code after every block outcome: demote the carried offcode.
    demote_offcode_repeat_mode(&mut shared.fse);
}
/// Encode a partition that is not split-boundary-derived: a single block.
pub(crate) fn encode_single_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    block: &mut BlockScratch,
    max_block_size: usize,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<Vec<u8>, Error> {
    let saved_row_rep = shared.row_rep;
    let saved_next_to_update = shared.row_next_to_update;
    let data = &input.frame[input.block_start..input.block_end];
    block.block_body.clear();
    let literals = shared.matcher.literals_buf.as_slice();
    let sequences = shared.matcher.seqs.as_slice();
    let ctx = EncodeBodyCtx {
        params: input.params,
        prev_huf: shared.prev_huf.as_ref(),
        prev_fse: &shared.fse,
        max_block_size,
        entropy,
        sequences: seq_scratch,
    };
    let section =
        match encode_compressed_body(data, literals, sequences, &mut block.block_body, ctx) {
            Ok(section) => section,
            Err(e) => {
                shared.row_rep = saved_row_rep;
                shared.row_next_to_update = saved_next_to_update;
                return Err(e);
            }
        };
    // C `ZSTD_compressSeqStore_singleBlock`: RLE promotion (not first block),
    // then the minGain/raw fallback; entropy tables are confirmed only on the
    // compressed path.
    if !input.first_block && section.size < RLE_MAX_LENGTH && data.iter().all(|&b| b == data[0]) {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
        demote_offcode_repeat_mode(&mut shared.fse);
        return Ok(encode_rle_block(
            data[0],
            u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
            input.last_block,
        ));
    }
    if section.size
        >= data
            .len()
            .saturating_sub(min_gain(data.len(), input.params.strategy))
        || block.block_body.len() >= data.len()
    {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
        demote_offcode_repeat_mode(&mut shared.fse);
        return Ok(encode_raw_block(data, input.last_block));
    }
    if let Some(table) = section.fresh_table.clone() {
        shared.prev_huf = Some(PrevHufTable {
            table,
            repeat_mode: RepeatMode::Check,
        });
    }
    carry_forward_fse(&section, shared);
    let result = make_partition_block(&section, &block.block_body, input.last_block);
    if result.is_err() {
        shared.row_rep = saved_row_rep;
        shared.row_next_to_update = saved_next_to_update;
    }
    result
}

pub(crate) struct PartitionState<'a> {
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) src_bytes_total: usize,
    pub(crate) partition_start: usize,
    pub(crate) d_rep: RepStartType,
    pub(crate) c_rep: RepStartType,
}

pub(crate) fn resolve_partition_repcodes(
    seqs: &mut [CompressSeq],
    d_rep: &mut RepStartType,
    c_rep: &mut RepStartType,
) {
    for seq in seqs.iter_mut() {
        let ll0 = u32::from(seq.literals_length == 0);
        let off_base = seq.off_base;
        if off_base == 0 || off_base > REP_START_LEN {
            // plain offset (or invalid); nothing to resolve
        } else {
            let d_raw = resolve_repcode_to_raw_offset(d_rep, off_base, ll0);
            let c_raw = resolve_repcode_to_raw_offset(c_rep, off_base, ll0);
            if d_raw != c_raw {
                seq.off_base = c_raw + REP_START_LEN;
            }
        }
        update_rep(d_rep, seq.off_base, ll0);
        update_rep(c_rep, off_base, ll0);
    }
}

/// Everything `encode_partition` needs beyond the block input: the running
/// partition state, scratch/refs, and the boundary it closes (the last
/// partition additionally wraps the trailing literals).
pub(crate) struct PartitionCtx<'a> {
    pub(crate) input: &'a SplitBlockInput<'a>,
    pub(crate) state: &'a mut PartitionState<'a>,
    pub(crate) boundary: usize,
    pub(crate) last_partition: bool,
    pub(crate) shared: &'a mut FrameShared,
    pub(crate) block: &'a mut BlockScratch,
    pub(crate) max_block_size: usize,
    pub(crate) entropy: &'a mut EntropyScratch,
    pub(crate) seq_scratch: &'a mut SequenceScratch,
}

pub(crate) fn encode_partition(ctx: &mut PartitionCtx<'_>) -> Result<RepStartType, Error> {
    let boundary = ctx.boundary;
    let last_partition = ctx.last_partition;
    let input = ctx.input;
    let partition_start = ctx.state.partition_start;
    let sequences = ctx.shared.matcher.seqs.as_slice();
    let partition_seqs = &sequences[partition_start..boundary];
    literal_offsets(sequences, &mut ctx.shared.matcher.literal_offsets);
    let lit_prefix = ctx.shared.matcher.literal_offsets.as_slice();
    // The final partition's literals extend to the end of the literals buffer
    // (C `ZSTD_deriveSeqStoreChunk`: for the last chunk `lit` stays at the
    // original end, including trailing literals not covered by sequences).
    let partition_literals = if last_partition {
        &ctx.shared.matcher.literals_buf[lit_prefix[partition_start]..]
    } else {
        literals_slice(
            ctx.shared.matcher.literals_buf.as_slice(),
            lit_prefix,
            partition_start,
            boundary,
        )?
    };
    let lit_bytes = count_seq_store_literals_bytes(partition_seqs);
    let match_bytes = count_seq_store_match_bytes(partition_seqs);
    let src_bytes_partition = lit_bytes + match_bytes;
    let partition_start_src = input.block_start + ctx.state.src_bytes_total;
    ctx.state.src_bytes_total += src_bytes_partition;
    // The final partition also covers any trailing literals not covered by
    // sequences (blockSize - srcBytesTotal).
    let partition_data_len = if last_partition {
        input.block_end - partition_start_src
    } else {
        src_bytes_partition
    };
    let partition_end_src = (partition_start_src + partition_data_len).min(input.block_end);
    let data = &input.frame[partition_start_src..partition_end_src];

    let d_rep_original = ctx.state.d_rep;
    ctx.block.repaired_seqs.clear();
    ctx.block.repaired_seqs.extend_from_slice(partition_seqs);
    resolve_partition_repcodes(
        &mut ctx.block.repaired_seqs,
        &mut ctx.state.d_rep,
        &mut ctx.state.c_rep,
    );

    let last_block_flag = last_partition && input.last_block;
    ctx.block.block_body.clear();
    let enc_ctx = EncodeBodyCtx {
        params: input.params,
        prev_huf: ctx.shared.prev_huf.as_ref(),
        prev_fse: &ctx.shared.fse,
        max_block_size: ctx.max_block_size,
        entropy: ctx.entropy,
        sequences: ctx.seq_scratch,
    };
    let section = encode_compressed_body(
        data,
        partition_literals,
        ctx.block.repaired_seqs.as_slice(),
        &mut ctx.block.block_body,
        enc_ctx,
    );
    match section {
        Ok(section) => {
            let all_identical = data.iter().all(|&b| b == data[0]);
            if !input.first_block && section.size < RLE_MAX_LENGTH && all_identical {
                // C reference (zstd_compress.c, ZSTD_compressSeqStore_singleBlock):
                // `cSeqsSize == 1` (RLE) branch sets `*dRep = dRepOriginal` and
                // returns without confirming the entropy tables; the shared offcode
                // demotion below applies to RLE as well.
                let rle_bytes = u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?;
                ctx.state.d_rep = d_rep_original;
                demote_offcode_repeat_mode(&mut ctx.shared.fse);
                ctx.state.out.extend_from_slice(&encode_rle_block(
                    data[0],
                    rle_bytes,
                    last_block_flag,
                ));
            } else if section.size
                >= data
                    .len()
                    .saturating_sub(min_gain(data.len(), input.params.strategy))
                || ctx.block.block_body.len() >= data.len()
            {
                // Raw fallback (C `ZSTD_entropyCompressSeqStore` returns 0 when
                // `cSize >= blockSize - minGain`): reset the simulated repcode
                // history and do not confirm the entropy tables.
                ctx.state.d_rep = d_rep_original;
                demote_offcode_repeat_mode(&mut ctx.shared.fse);
                ctx.state
                    .out
                    .extend_from_slice(&encode_raw_block(data, last_block_flag));
            } else {
                if let Some(table) = section.fresh_table.clone() {
                    ctx.shared.prev_huf = Some(PrevHufTable {
                        table,
                        repeat_mode: RepeatMode::Check,
                    });
                }
                carry_forward_fse(&section, ctx.shared);
                let block = make_partition_block(&section, &ctx.block.block_body, last_block_flag)?;
                ctx.state.out.extend_from_slice(&block);
            }
        }
        Err(_) => {
            ctx.state.d_rep = d_rep_original;
            demote_offcode_repeat_mode(&mut ctx.shared.fse);
            ctx.state
                .out
                .extend_from_slice(&encode_raw_block(data, last_block_flag));
        }
    }
    ctx.state.partition_start = boundary;
    Ok(ctx.state.d_rep)
}

/// Port of C `ZSTD_compressBlock_splitBlock`: splits the block into partitions
/// and encodes each independently. Returns the concatenated block bytes.
pub(crate) fn encode_split_block(
    input: &SplitBlockInput,
    shared: &mut FrameShared,
    block: &mut BlockScratch,
    max_block_size: usize,
    entropy: &mut EntropyScratch,
    seq_scratch: &mut SequenceScratch,
) -> Result<Vec<u8>, Error> {
    let nb_seq = shared.matcher.seqs.len();
    derive_block_splits(
        &shared.matcher.seqs,
        &shared.matcher.literals_buf,
        &input.params,
        shared.prev_huf.as_ref(),
        entropy,
        &mut shared.matcher.splits,
        &mut shared.matcher.literal_offsets,
    )?;
    let splits_len = shared.matcher.splits.len();
    if splits_len == 0 {
        return encode_single_block(input, shared, block, max_block_size, entropy, seq_scratch);
    }

    let mut out = Vec::new();
    let mut state = PartitionState {
        out: &mut out,
        src_bytes_total: 0,
        partition_start: 0,
        d_rep: shared.row_rep,
        c_rep: shared.row_rep,
    };
    let splits = shared.matcher.splits.clone();
    let mut ctx = PartitionCtx {
        input,
        boundary: 0,
        last_partition: false,
        state: &mut state,
        shared,
        block,
        max_block_size,
        entropy,
        seq_scratch,
    };
    let splits_iter = splits.iter().copied();
    for boundary in splits_iter {
        ctx.boundary = boundary;
        ctx.last_partition = false;
        encode_partition(&mut ctx)?;
    }
    ctx.boundary = nb_seq;
    ctx.last_partition = true;
    let final_d_rep = encode_partition(&mut ctx)?;
    shared.row_rep = final_d_rep;
    Ok(out)
}
