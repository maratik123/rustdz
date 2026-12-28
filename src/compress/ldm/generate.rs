use super::hash::{
    LDM_BATCH_SIZE, LdEntry, LdState, LdmParams, RollingHashState, gear_feed, gear_init,
    gear_reset, insert_entry,
};
use super::search::{BucketSearchParams, find_best, offset_to_raw};
use crate::common::offset_to_offbase;
use crate::compress::consts::{HASH_READ_SIZE, WINDOW_START_INDEX};
use crate::compress::strategy::btopt_price::Match;
use crate::error::Error;
use xxhash_rust::xxh64::xxh64;

// Mirrors C `ZSTD_optLdm_t` / `ZSTD_optLdm_skipRawSeqStoreBytes` /
// `ZSTD_opt_getNextMatchAndUpdateSeqStore` / `ZSTD_optLdm_maybeAddMatch` /
// `ZSTD_optLdm_processMatchCandidate` (`zstd_opt.c`, noDict).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawSeq {
    pub(crate) offset: u32,
    pub(crate) lit_length: u32,
    pub(crate) match_length: u32,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct RawSeqStore {
    pub(crate) seq: Vec<RawSeq>,
    pub(crate) pos: usize,
    pub(crate) pos_in_sequence: usize,
    pub(crate) capacity: usize,
}
pub(crate) struct OptLdm<'a> {
    pub(crate) seq_store: &'a mut RawSeqStore,
    pub(crate) start_pos_in_block: u32,
    pub(crate) end_pos_in_block: u32,
    pub(crate) offset: u32,
}
impl<'a> OptLdm<'a> {
    pub(crate) const fn new(seq_store: &'a mut RawSeqStore) -> Self {
        Self {
            seq_store,
            start_pos_in_block: u32::MAX,
            end_pos_in_block: u32::MAX,
            offset: 0,
        }
    }
}
/// Mirrors C `ZSTD_optLdm_skipRawSeqStoreBytes`.
pub(crate) fn opt_ldm_skip_raw_seq_store_bytes(store: &mut RawSeqStore, nb_bytes: usize) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let mut curr_pos = (store.pos_in_sequence + nb_bytes) as u32;
    while curr_pos > 0 && store.pos < store.seq.len() {
        let curr_seq = &store.seq[store.pos];
        let total = curr_seq.lit_length + curr_seq.match_length;
        if curr_pos >= total {
            curr_pos -= total;
            store.pos += 1;
        } else {
            store.pos_in_sequence = curr_pos as usize;
            break;
        }
    }
    if curr_pos == 0 || store.pos >= store.seq.len() {
        store.pos_in_sequence = 0;
    }
}
/// Mirrors C `ZSTD_opt_getNextMatchAndUpdateSeqStore`.
pub(crate) fn opt_get_next_match_and_update_seq_store(
    opt_ldm: &mut OptLdm,
    curr_pos_in_block: u32,
    block_bytes_remaining: u32,
) {
    let size = opt_ldm.seq_store.seq.len();
    if size == 0 || opt_ldm.seq_store.pos >= size {
        opt_ldm.start_pos_in_block = u32::MAX;
        opt_ldm.end_pos_in_block = u32::MAX;
        return;
    }
    let curr_seq = &opt_ldm.seq_store.seq[opt_ldm.seq_store.pos];
    let curr_block_end_pos = curr_pos_in_block + block_bytes_remaining;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let literals_bytes_remaining = curr_seq
        .lit_length
        .saturating_sub(opt_ldm.seq_store.pos_in_sequence as u32);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let match_bytes_remaining = if literals_bytes_remaining == 0 {
        curr_seq.match_length - (opt_ldm.seq_store.pos_in_sequence as u32 - curr_seq.lit_length)
    } else {
        curr_seq.match_length
    };

    if literals_bytes_remaining >= block_bytes_remaining {
        opt_ldm.start_pos_in_block = u32::MAX;
        opt_ldm.end_pos_in_block = u32::MAX;
        opt_ldm_skip_raw_seq_store_bytes(&mut *opt_ldm.seq_store, block_bytes_remaining as usize);
        return;
    }

    opt_ldm.start_pos_in_block = curr_pos_in_block + literals_bytes_remaining;
    opt_ldm.end_pos_in_block = opt_ldm.start_pos_in_block + match_bytes_remaining;
    opt_ldm.offset = curr_seq.offset;

    if opt_ldm.end_pos_in_block > curr_block_end_pos {
        opt_ldm.end_pos_in_block = curr_block_end_pos;
        opt_ldm_skip_raw_seq_store_bytes(
            &mut *opt_ldm.seq_store,
            (curr_block_end_pos - curr_pos_in_block) as usize,
        );
    } else {
        opt_ldm_skip_raw_seq_store_bytes(
            &mut *opt_ldm.seq_store,
            (literals_bytes_remaining + match_bytes_remaining) as usize,
        );
    }
}
/// Mirrors C `ZSTD_optLdm_maybeAddMatch`.
pub(crate) fn opt_ldm_maybe_add_match(
    matches: &mut Vec<Match>,
    opt_ldm: &OptLdm,
    curr_pos_in_block: u32,
    min_match: u32,
) {
    use crate::compress::consts::ZSTD_OPT_NUM;
    // C uses U32 wraparound here; the guard below discards the wrapped values.
    let pos_diff = curr_pos_in_block.wrapping_sub(opt_ldm.start_pos_in_block);
    let candidate_match_length = opt_ldm
        .end_pos_in_block
        .wrapping_sub(opt_ldm.start_pos_in_block)
        .wrapping_sub(pos_diff);

    if curr_pos_in_block < opt_ldm.start_pos_in_block
        || curr_pos_in_block >= opt_ldm.end_pos_in_block
        || candidate_match_length < min_match
    {
        return;
    }

    if matches.is_empty()
        || (candidate_match_length > matches[matches.len() - 1].len && matches.len() < ZSTD_OPT_NUM)
    {
        let candidate_off_base = offset_to_offbase(opt_ldm.offset);
        matches.push(Match {
            off: candidate_off_base,
            len: candidate_match_length,
        });
    }
}
/// Mirrors C `ZSTD_optLdm_processMatchCandidate`.
pub(crate) fn opt_ldm_process_match_candidate(
    opt_ldm: &mut OptLdm,
    matches: &mut Vec<Match>,
    curr_pos_in_block: u32,
    remaining_bytes: u32,
    min_match: u32,
) {
    if opt_ldm.seq_store.seq.is_empty() || opt_ldm.seq_store.pos >= opt_ldm.seq_store.seq.len() {
        return;
    }

    if curr_pos_in_block >= opt_ldm.end_pos_in_block {
        if curr_pos_in_block > opt_ldm.end_pos_in_block {
            let pos_overshoot = curr_pos_in_block - opt_ldm.end_pos_in_block;
            opt_ldm_skip_raw_seq_store_bytes(&mut *opt_ldm.seq_store, pos_overshoot as usize);
        }
        opt_get_next_match_and_update_seq_store(opt_ldm, curr_pos_in_block, remaining_bytes);
    }
    opt_ldm_maybe_add_match(matches, opt_ldm, curr_pos_in_block, min_match);
}
// mirrors `ZSTD_ldm_generateSequences` (`zstd_ldm.c`) for the noDict path:
// one chunk (blocks are <= 1 MiB), no window overflow correction, no
// max-distance enforcement, no extDict. `src` is the window slice; positions
// are window-relative (`block_start..block_end`). The LdState hash table
// Mirrors the noDict path of `ZSTD_ldm_generateSequences` (`zstd_ldm.c`).
// The chunk loop handles the kMaxChunkSize chunks of one block (blocks are
// <= 131072 bytes, i.e. at most one chunk per block), keeping the hash table
// and window limits persistent across blocks of a frame.
pub(crate) fn generate_sequences(
    state: &mut LdState,
    store: &mut RawSeqStore,
    params: &LdmParams,
    src: &[u8],
    block_start: usize,
    block_end: usize,
) -> Result<usize, Error> {
    let src_size = block_end - block_start;
    let max_dist = 1u64 << params.window_log;
    let k_max_chunk_size = 1usize << 20;
    let nb_chunks =
        (src_size / k_max_chunk_size) + usize::from(!src_size.is_multiple_of(k_max_chunk_size));
    let mut leftover_size = 0usize;

    // C chunk loop condition: `sequences->size < sequences->capacity`;
    // stop (success) once the store is full, rather than erroring in the
    // next chunk. The internal guard still errors on a mid-chunk overflow.
    for chunk in 0..nb_chunks {
        if store.seq.len() >= store.capacity {
            break;
        }
        let chunk_start_rel = chunk * k_max_chunk_size;
        let chunk_start_raw = block_start + chunk_start_rel;
        let remaining = src_size - chunk_start_rel;
        let chunk_end_raw = chunk_start_raw + remaining.min(k_max_chunk_size);
        let chunk_size = chunk_end_raw - chunk_start_raw;
        let prev_size = store.seq.len();

        // 1. Overflow correction, if indices are getting too large.
        if window_need_overflow_correction(state, chunk_end_raw) {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            let correction = window_correct_overflow(state, chunk_start_raw, max_dist as u32);
            ldm_reduce_table(
                state.hash_table.as_mut_slice(),
                1usize << params.hash_log,
                correction,
            );
            state.loaded_dict_end = 0;
        }
        // 2. Enforce the maximum allowed distance.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "seq store positions and lengths are window-relative and fit in u32"
        )]
        window_enforce_max_dist(state, chunk_end_raw, max_dist as u32);
        // 3. Generate the sequences for the chunk.
        let new_leftover =
            generate_sequences_internal(state, store, params, src, chunk_start_raw, chunk_end_raw)?;
        // 4. Append the new leftover literals to the first newly generated sequence.
        if prev_size < store.seq.len() {
            let seq = &mut store.seq[prev_size];
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            {
                seq.lit_length = seq.lit_length.saturating_add(leftover_size as u32);
            }
            leftover_size = new_leftover;
        } else {
            leftover_size += chunk_size;
        }
    }

    Ok(leftover_size)
}
/// Mirrors C `ZSTD_window_update` (`zstd_compress_internal.h`), noDict.
///
/// `new_input_segment` emulates the C `src != nextSrc` pointer-inequality
/// that holds between differently-allocated input segments (virtual-frame
/// positions are contiguous, so callers pass this for the very first update
/// after window init and for the job 0 chunk when a dictionary is present).
/// Returns non-zero (true) when the segment is contiguous.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    reason = "C window-relative index arithmetic keeps u32 chains of i64"
)]
pub(crate) fn window_update(
    state: &mut LdState,
    src_raw: i64,
    src_size: usize,
    force_non_contiguous: bool,
    new_input_segment: bool,
) -> bool {
    if src_size == 0 {
        return true;
    }
    let ip = src_raw;
    let contiguous = !(state.next_src != ip || force_non_contiguous || new_input_segment);
    if !contiguous {
        let distance_from_base = state.next_src - state.base;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "window-relative offsets are fit in u32"
        )]
        let distance_u32 = distance_from_base as u32;
        state.low_limit = state.dict_limit;
        state.dict_limit = distance_u32;
        state.dict_base_raw = state.base;
        state.base = ip - distance_from_base;
        if state.dict_limit - state.low_limit < HASH_READ_SIZE as u32 {
            state.low_limit = state.dict_limit;
        }
    }
    state.next_src = ip + src_size as i64;
    let ip_end = ip + src_size as i64;
    if (ip_end > state.dict_base_raw + state.low_limit as i64)
        && (ip < state.dict_base_raw + state.dict_limit as i64)
    {
        let high_input_idx = ip_end - state.dict_base_raw;
        let low_limit_max = high_input_idx.min(state.dict_limit as i64) as u32;
        state.low_limit = low_limit_max;
    }
    contiguous
}

/// Mirrors `ZSTD_ldm_fillHashTable` (`zstd_ldm.c`). `dict` holds the dictionary
/// bytes starting at raw 0; entry offsets are window-relative to `state.base`.
pub(crate) fn fill_dict_hash_table(state: &mut LdState, dict: &[u8], params: &LdmParams) {
    let min_match_length = params.min_match_length as usize;
    // `with_overrides` clamps bucket_size_log <= hash_log; saturating keeps
    // manually-built params from underflowing instead of panicking.
    let h_bits = params.hash_log.saturating_sub(params.bucket_size_log);
    let bucket_size_log = params.bucket_size_log;
    let mut hash_state = gear_init(params);
    let mut ip = 0usize;
    while ip < dict.len() {
        let mut splits = [0usize; LDM_BATCH_SIZE];
        let mut num_splits = 0usize;
        let hashed = gear_feed(&mut hash_state, &dict[ip..], &mut splits, &mut num_splits);
        for &split in splits.iter().take(num_splits) {
            if ip + split < min_match_length {
                continue;
            }
            let local_split = ip + split - min_match_length;
            let xxhash = xxh64(&dict[local_split..local_split + min_match_length], 0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "window-relative offsets are fit in u32"
            )]
            let hash = (xxhash & ((1u64 << h_bits) - 1)) as u32;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "window-relative offsets are fit in u32"
            )]
            let entry = LdEntry {
                offset: (local_split as u64).wrapping_sub_signed(state.base) as u32,
                checksum: (xxhash >> 32) as u32,
            };
            insert_entry(state, hash as usize, entry, bucket_size_log);
        }
        ip += hashed;
        if hashed == 0 {
            break;
        }
    }
}

// Mirrors `ZSTD_window_needOverflowCorrection` (`zstd_window.h`) with the
// default (non-fuzzing) `ZSTD_WINDOW_OVERFLOW_CORRECT_FREQUENTLY = 0`.
const ZSTD_CURRENT_MAX: u64 = 3500 * (1 << 20); // ZSTD_CURRENT_MAX = 3500 MiB
const fn window_need_overflow_correction(state: &LdState, chunk_end_raw: usize) -> bool {
    let curr = (chunk_end_raw as u64).wrapping_sub_signed(state.base);
    curr > ZSTD_CURRENT_MAX
}
// Mirrors `ZSTD_window_correctOverflow` (`zstd_window.h`) with cycleLog = 0.
// Returns the correction made to the indices (applied to the hash table via
// `ldm_reduce_table`); base and limits are shifted accordingly.
pub(crate) fn window_correct_overflow(
    state: &mut LdState,
    chunk_start_raw: usize,
    max_dist: u32,
) -> u32 {
    let cycle_size = 1u32 << 0;
    let cycle_mask = cycle_size - 1;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let curr = (chunk_start_raw as u64).wrapping_sub_signed(state.base) as u32;
    let current_cycle = curr & cycle_mask;
    let current_cycle_correction = if current_cycle < WINDOW_START_INDEX {
        cycle_size.max(WINDOW_START_INDEX)
    } else {
        0
    };
    let new_current = current_cycle + current_cycle_correction + max_dist.max(cycle_size);
    let correction = curr - new_current;

    state.base += i64::from(correction);
    state.dict_base_raw = state.dict_base_raw.saturating_add(i64::from(correction));
    if state.low_limit < correction + WINDOW_START_INDEX {
        state.low_limit = WINDOW_START_INDEX;
    } else {
        state.low_limit -= correction;
    }
    if state.dict_limit < correction + WINDOW_START_INDEX {
        state.dict_limit = WINDOW_START_INDEX;
    } else {
        state.dict_limit -= correction;
    }
    correction
}
// Mirrors `ZSTD_window_enforceMaxDist` (`zstd_window.h`), noDict (loadedDictEnd == 0).
const fn window_enforce_max_dist(state: &mut LdState, chunk_end_raw: usize, max_dist: u32) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let block_end_idx = (chunk_end_raw as u64).wrapping_sub_signed(state.base) as u32;
    let loaded_dict_end = state.loaded_dict_end;
    if block_end_idx > max_dist.saturating_add(loaded_dict_end) {
        let new_low_limit = block_end_idx - max_dist;
        if state.low_limit < new_low_limit {
            state.low_limit = new_low_limit;
        }
        if state.dict_limit < state.low_limit {
            state.dict_limit = state.low_limit;
        }
        state.loaded_dict_end = 0;
    }
}
// Mirrors `ZSTD_ldm_reduceTable` (`zstd_ldm.c`).
pub(crate) fn ldm_reduce_table(table: &mut [LdEntry], size: usize, reducer_value: u32) {
    for entry in table.iter_mut().take(size) {
        if entry.offset < reducer_value {
            entry.offset = 0;
        } else {
            entry.offset -= reducer_value;
        }
    }
}
// Mirrors `ZSTD_ldm_generateSequences_internal` (`zstd_ldm.c`).
// `src` is the full frame slice; positions are absolute raw coords. Returns the
// leftover literal distance (bytes from the last generated sequence to `iend`).
// When `low_limit < dict_limit` (extDict), dict entries (offset < dict_limit)
// are counted with the 2-segment forward/backward helpers; otherwise the
// noDict path applies.
struct CandidateOutcome {
    anchor: usize,
    ip: usize,
    skip_ahead: bool,
}

struct CandidateBuffers<'a> {
    splits: &'a mut [usize],
    candidate_split: &'a mut [usize],
    candidate_hash: &'a mut [u32],
    candidate_checksum: &'a mut [u32],
}

fn record_candidates(
    src: &[u8],
    ip: usize,
    ilimit: usize,
    min_match_length: usize,
    h_bits: u32,
    hash_state: &mut RollingHashState,
    buffers: &mut CandidateBuffers<'_>,
) -> (usize, usize) {
    let mut num_splits = 0usize;
    let hashed = gear_feed(
        hash_state,
        &src[ip..ilimit],
        buffers.splits,
        &mut num_splits,
    );
    for n in 0..num_splits {
        let split = ip + buffers.splits[n] - min_match_length;
        let xxhash = xxh64(&src[split..split + min_match_length], 0);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "seq store positions and lengths are window-relative and fit in u32"
        )]
        let hash = (xxhash & ((1u64 << h_bits) - 1)) as u32;
        buffers.candidate_split[n] = split;
        buffers.candidate_hash[n] = hash;
        buffers.candidate_checksum[n] = (xxhash >> 32) as u32;
    }
    (hashed, num_splits)
}

struct ProcessContext<'a> {
    state: &'a mut LdState,
    store: &'a mut RawSeqStore,
    params: &'a LdmParams,
    src: &'a [u8],
    hash_state: &'a mut RollingHashState,
    anchor: usize,
    ip: usize,
    hashed: usize,
    base: i64,
    lowest_index: u32,
    low_prefix_raw: usize,
    min_match_length: usize,
    iend: usize,
    ents_per_bucket: usize,
    ext_dict: bool,
    dict_limit: u32,
    dict_base_raw: i64,
    dict_start_raw: usize,
    dict_end_raw: usize,
}

fn process_candidate(
    ctx: &mut ProcessContext<'_>,
    split: usize,
    checksum: u32,
    hash: u32,
) -> Result<CandidateOutcome, Error> {
    let state = &mut *ctx.state;
    let store = &mut *ctx.store;
    let params = ctx.params;
    let src = ctx.src;
    let hash_state = &mut *ctx.hash_state;
    let anchor = ctx.anchor;
    let ip = ctx.ip;
    let hashed = ctx.hashed;
    let base = ctx.base;
    let lowest_index = ctx.lowest_index;
    let low_prefix_raw = ctx.low_prefix_raw;
    let min_match_length = ctx.min_match_length;
    let iend = ctx.iend;
    let ents_per_bucket = ctx.ents_per_bucket;
    let ext_dict = ctx.ext_dict;
    let dict_limit = ctx.dict_limit;
    let dict_base_raw = ctx.dict_base_raw;
    let dict_start_raw = ctx.dict_start_raw;
    let dict_end_raw = ctx.dict_end_raw;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let new_entry = LdEntry {
        offset: (split as u64).wrapping_sub_signed(base) as u32,
        checksum,
    };

    if split < anchor {
        insert_entry(state, hash as usize, new_entry, params.bucket_size_log);
        return Ok(CandidateOutcome {
            anchor,
            ip,
            skip_ahead: false,
        });
    }

    let Some((best_entry, forward_match_length, backward_match_length)) = find_best(
        state,
        &BucketSearchParams {
            src,
            split,
            checksum,
            hash: hash as usize,
            anchor,
            lowest_index,
            low_prefix_raw,
            min_match_length,
            iend,
            ents_per_bucket,
            ext_dict,
            dict_limit,
            dict_base_raw,
            dict_start_raw,
            dict_end_raw,
            base,
        },
    ) else {
        insert_entry(state, hash as usize, new_entry, params.bucket_size_log);
        return Ok(CandidateOutcome {
            anchor,
            ip,
            skip_ahead: false,
        });
    };

    let m_length = forward_match_length + backward_match_length;
    // C: offset = (split - base) - bestEntry.offset (window coordinates).
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let split_offset = (split as u64).wrapping_sub_signed(base) as u32;
    let offset = split_offset.saturating_sub(best_entry.offset) as usize;

    if store.seq.len() >= store.capacity {
        return Err(Error::DestinationTooSmall);
    }
    let lit_length = split - backward_match_length - anchor;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    store.seq.push(RawSeq {
        offset: offset as u32,
        lit_length: lit_length as u32,
        match_length: m_length as u32,
    });

    insert_entry(state, hash as usize, new_entry, params.bucket_size_log);

    let anchor = split + forward_match_length;

    // Repeating/overlapping pattern: skip ahead.
    if anchor > ip + hashed {
        gear_reset(hash_state, &src[anchor - min_match_length..anchor]);
        return Ok(CandidateOutcome {
            anchor,
            ip: anchor - hashed,
            skip_ahead: true,
        });
    }
    Ok(CandidateOutcome {
        anchor,
        ip,
        skip_ahead: false,
    })
}

fn generate_sequences_internal(
    state: &mut LdState,
    store: &mut RawSeqStore,
    params: &LdmParams,
    src: &[u8],
    chunk_start_raw: usize,
    chunk_end_raw: usize,
) -> Result<usize, Error> {
    let min_match_length = params.min_match_length as usize;
    let ents_per_bucket = 1usize << params.bucket_size_log;
    // `apply_overrides`/`new` guarantee bucket_size_log <= hash_log; saturating
    // keeps manually-built params from underflowing instead of panicking.
    let h_bits = params.hash_log.saturating_sub(params.bucket_size_log);
    let dict_limit = state.dict_limit;
    let ext_dict = state.low_limit < dict_limit;
    let lowest_index = if ext_dict {
        state.low_limit
    } else {
        dict_limit
    };
    let base = state.base;
    let dict_base_raw = state.dict_base_raw;
    let low_prefix_raw = offset_to_raw(base, dict_limit);
    let dict_start_raw = offset_to_raw(dict_base_raw, lowest_index);
    let dict_end_raw = offset_to_raw(dict_base_raw, dict_limit);

    let istart = chunk_start_raw;
    let iend = chunk_end_raw;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);

    let mut anchor = istart;
    let mut ip = istart;
    let mut hash_state = gear_init(params);

    let src_size = iend - istart;
    if src_size < min_match_length {
        return Ok(iend - anchor);
    }

    gear_reset(&mut hash_state, &src[istart..istart + min_match_length]);
    ip += min_match_length;

    let mut splits = [0usize; LDM_BATCH_SIZE];
    let mut candidate_split = [0usize; LDM_BATCH_SIZE];
    let mut candidate_hash = [0u32; LDM_BATCH_SIZE];
    let mut candidate_checksum = [0u32; LDM_BATCH_SIZE];

    while ip < ilimit {
        let (hashed, num_splits) = record_candidates(
            src,
            ip,
            ilimit,
            min_match_length,
            h_bits,
            &mut hash_state,
            &mut CandidateBuffers {
                splits: &mut splits,
                candidate_split: &mut candidate_split,
                candidate_hash: &mut candidate_hash,
                candidate_checksum: &mut candidate_checksum,
            },
        );

        for n in 0..num_splits {
            let outcome = process_candidate(
                &mut ProcessContext {
                    state,
                    store,
                    params,
                    src,
                    hash_state: &mut hash_state,
                    anchor,
                    ip,
                    hashed,
                    base,
                    lowest_index,
                    low_prefix_raw,
                    min_match_length,
                    iend,
                    ents_per_bucket,
                    ext_dict,
                    dict_limit,
                    dict_base_raw,
                    dict_start_raw,
                    dict_end_raw,
                },
                candidate_split[n],
                candidate_checksum[n],
                candidate_hash[n],
            )?;
            anchor = outcome.anchor;
            if outcome.skip_ahead {
                ip = outcome.ip;
                break;
            }
        }

        ip += hashed;
    }

    Ok(iend - anchor)
}
impl RawSeqStore {
    pub(crate) const fn new(capacity: usize) -> Self {
        Self {
            seq: Vec::new(),
            pos: 0,
            pos_in_sequence: 0,
            capacity,
        }
    }

    /// Clears the store's contents while retaining capacity.
    pub(crate) fn clear_keep_capacity(&mut self) {
        self.seq.clear();
        self.pos = 0;
        self.pos_in_sequence = 0;
    }
}
