//! Port of the C `ZSTD_ldm_blockCompress` non-opt path — the MT per-job
//! external-sequence-store consumption.
//!
//! Fast and `DFast` (absolute-position strategies that carry rep/table state
//! across blocks), the column-based Greedy/Lazy/Lazy2/BtLazy2 matchfinders
//! (6.8.8.2–6.8.8.5), and the row-based Greedy/Lazy/Lazy2 matchfinders
//! (6.8.8.7d/8d) are dispatched into this wrapper.
//!
//! The wrapper owns the rep history and the table-update position across
//! blocks of a job:
//! - The wrapper-owned `rep[]` is handed to the strategies indirectly
//!   (`FastState.rep_offset` / `DoubleFastShared.offset`) before each segment call;
//!   the strategies write the post-call rep history back into those slots,
//!   which the wrapper then rotates after each segment (as C does).
//! - The C tables are filled once per segment boundary via
//!   `fill_fast_tables` (Fast/DFast only); the other strategies fill internally.
//!
//! Known approximations: the LDM wrapper stores each external sequence's
//! literal run and match verbatim (offsets and lengths are not re-derived
//! from the block-compressor output), exactly as C does.

use crate::common::{RepStartType, offset_to_offbase};
use crate::compress::block::FrameShared;
use crate::compress::hash_table::hash_ptr;
use crate::compress::ldm::generate::{RawSeq, RawSeqStore};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch;
use crate::compress::params::resolve_row_match_finder;
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::btlazy2::btlazy2_sequences;
use crate::compress::strategy::double_fast::double_fast_sequences;
use crate::compress::strategy::fast::fast_sequences;
use crate::compress::strategy::greedy::greedy_sequences;
use crate::compress::strategy::greedy_row::greedy_row_sequences;
use crate::compress::strategy::lazy::lazy_sequences;
use crate::compress::strategy::lazy_row::{lazy_row_sequences, lazy2_row_sequences};
use crate::compress::strategy::lazy2::lazy2_sequences;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

const HASH_READ_SIZE: usize = 8;

/// C `ZSTD_ldm_skipSequences`: consume `src_size` bytes of the external
/// sequence store in place.
fn ldm_skip_sequences(
    store: &mut RawSeqStore,
    src_size: usize,
    min_match: u32,
) -> Result<(), Error> {
    let mut src_size = u32::try_from(src_size).map_err(|_| Error::InvalidBlock)?;
    while src_size > 0 && store.pos < store.seq.len() {
        let current = store.seq[store.pos];
        if src_size <= current.lit_length {
            // Skip past srcSize literals.
            store.seq[store.pos].lit_length -= src_size;
            return Ok(());
        }
        src_size -= current.lit_length;
        store.seq[store.pos].lit_length = 0;
        if src_size < current.match_length {
            // Skip past the first srcSize of the match.
            let new_match = current.match_length - src_size;
            store.seq[store.pos].match_length = new_match;
            if new_match < min_match {
                // The match is too short: omit it and merge its leftover into
                // the next sequence's literal run.
                if store.pos + 1 < store.seq.len() {
                    let next = &mut store.seq[store.pos + 1];
                    next.lit_length += new_match;
                }
                store.pos += 1;
            }
            return Ok(());
        }
        src_size -= current.match_length;
        store.seq[store.pos].match_length = 0;
        store.pos += 1;
    }
    Ok(())
}

/// C `maybeSplitSequence`: returns the sequence to handle; the store is advanced
/// in place (see `ldm_skip_sequences`). Positions are kept in u32 because the
/// C store fields are all u32.
fn maybe_split_sequence(
    store: &mut RawSeqStore,
    remaining: usize,
    min_match: u32,
) -> Result<RawSeq, Error> {
    if store.pos >= store.seq.len() {
        return Err(Error::InvalidBlock);
    }
    let remaining = u32::try_from(remaining).map_err(|_| Error::InvalidBlock)?;
    let mut sequence = store.seq[store.pos];
    if sequence.offset == 0 {
        return Err(Error::InvalidBlock);
    }
    // Likely: no partial sequence.
    if remaining >= sequence.lit_length + sequence.match_length {
        store.pos += 1;
        return Ok(sequence);
    }
    // Cut the sequence short (offset == 0 => the rest is literals).
    if remaining <= sequence.lit_length {
        sequence.offset = 0;
    } else {
        sequence.match_length = remaining - sequence.lit_length;
        if sequence.match_length < min_match {
            sequence.offset = 0;
        }
    }
    // Skip past `remaining` bytes in the store.
    ldm_skip_sequences(store, remaining as usize, min_match)?;
    Ok(sequence)
}

/// C `ZSTD_ldm_limitTableUpdate`: shrink `nextToUpdate` toward the anchor when
/// it is far away.
fn limit_table_update(next_to_update: &mut usize, anchor: usize) {
    let curr = anchor;
    if curr > *next_to_update + 1024 {
        *next_to_update = curr - usize::min(512, curr - *next_to_update - 1024);
    }
}

/// `DFast` double-hash fill: insert [`ip_start`, `ip_end`) — `ip_start..ip_end` inclusive step 3.
/// `long_table`/`small_table` are resized if fresh.
fn dfast_fill_tables(
    frame: &[u8],
    ip_start: usize,
    ip_end: usize,
    params: &CParams,
    long_table: &mut Vec<u32>,
    small_table: &mut Vec<u32>,
) -> Result<(), Error> {
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    if long_table.is_empty() {
        long_table.resize(1usize << hlog_long, 0);
    }
    if small_table.is_empty() {
        small_table.resize(1usize << hlog_small, 0);
    }
    let mut ip = ip_start;
    while ip + 2 <= ip_end {
        let curr = ip;
        let lg = hash_ptr(&frame[ip..], hlog_long, MinMatch::MinMatch8);
        let ls = hash_ptr(&frame[ip..], hlog_small, params.min_match);
        long_table[lg as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        small_table[ls as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        ip += 3;
    }
    Ok(())
}

/// C `ZSTD_ldm_fillFastTables` (Fast/DFast only; other strategies fill
/// internally). Fills the history tables from `next_to_update` to `end -
/// HASH_READ_SIZE`. Positions are absolute (frame-relative).
#[expect(
    clippy::too_many_arguments,
    reason = "keeps the C fill signature literal"
)]
fn fill_fast_tables(
    strategy: Strategy,
    frame: &[u8],
    next_to_update: usize,
    end: usize,
    params: &CParams,
    long_table: &mut Vec<u32>,
    small_table: &mut Vec<u32>,
    fast_table: &mut Vec<u32>,
) -> Result<(), Error> {
    let iend = end.saturating_sub(HASH_READ_SIZE);
    match strategy {
        Strategy::Fast => {
            let hlog = params.hash_log.get();
            if fast_table.is_empty() {
                fast_table.resize(1usize << hlog, 0);
            }
            let mut ip = next_to_update;
            while ip + 3 < iend + 2 {
                let h = hash_ptr(&frame[ip..], hlog, params.min_match);
                fast_table[h as usize] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
                ip += 3;
            }
        }
        Strategy::DFast => {
            dfast_fill_tables(frame, next_to_update, iend, params, long_table, small_table)?;
        }
        _ => {}
    }
    Ok(())
}

/// Runs the non-opt LDM path for the block `frame[block_start..block_end]`.
/// Literal/sequence outputs are appended to `shared.matcher.literals_buf` /
/// `shared.matcher.seqs` (accumulated across the whole block, like the plain
/// path); the wrapper-owned `shared.ldm_rep` / `shared.ldm_next_to_update`
/// persist across blocks of the job.
#[expect(
    clippy::too_many_arguments,
    reason = "4.1-plan: threads the job-persistent wrapper state through the per-block LDM pipeline"
)]
pub(crate) fn ldm_block_compress(
    frame: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    shared: &mut FrameShared,
    workspace: &mut CompressWorkspace,
    max_block_size: usize,
    external_seqs: &mut RawSeqStore,
) -> Result<(), Error> {
    let strategy = params.strategy;
    let iend = block_end;
    let min_match = params.min_match as u32;
    let prefix_len = shared.prefix_len;
    // Row matchfinder resolution (auto mode). Currently unsupported in the
    // Rust port: call_block_compressor falls back to the column path with an
    // explicit TODO (see below). btlazy2 is column-only in C and in Rust.
    let row_enabled = resolve_row_match_finder(None, strategy, u32::from(params.window_log.get()));

    let mut next_to_update = shared.ldm_next_to_update;
    let mut rep = shared.ldm_rep;

    // DFast's `init_job_state` seeds tables for the prefix on the first call
    // but also resets `offset` to zero. Pre-seed the tables here (replicating
    // C `ZSTD_fillDoubleHashTableForCCtx`'s prefix loop) and mark the job
    // initialized so the strategy's init returns early without clobbering
    // the wrapper-owned rep history.
    if strategy == Strategy::DFast && !shared.dfast.initialized && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        dfast_fill_tables(
            frame,
            0,
            fi_end,
            params,
            &mut shared.matcher.hash_long,
            &mut shared.matcher.hash_small,
        )?;
        shared.dfast.initialized = true;
    }

    let mut ip = block_start;

    // Loop through each external sequence and compress the literal segment.
    while external_seqs.pos < external_seqs.seq.len() && ip < iend {
        let remaining = iend - ip;
        let sequence = maybe_split_sequence(external_seqs, remaining, min_match)?;
        // End signal: remaining content is literals.
        if sequence.offset == 0 {
            break;
        }
        if ip + sequence.lit_length as usize + sequence.match_length as usize > iend {
            return Err(Error::InvalidBlock);
        }

        // Fill tables for the block compressor.
        limit_table_update(&mut next_to_update, ip);
        fill_fast_tables(
            strategy,
            frame,
            next_to_update,
            ip,
            params,
            &mut shared.matcher.hash_long,
            &mut shared.matcher.hash_small,
            &mut shared.matcher.hash_fast,
        )?;

        // Run the block compressor on the literal segment.
        let (appended, internal_literal_sum) = call_block_compressor(
            strategy,
            frame,
            ip,
            ip + sequence.lit_length as usize,
            params,
            shared,
            workspace,
            max_block_size,
            &mut rep,
            &mut next_to_update,
            prefix_len,
            row_enabled,
        )?;
        ip += sequence.lit_length as usize;

        // Rotate the wrapper rep (now holding the strategy write-back).
        rep[2] = rep[1];
        rep[1] = rep[0];
        rep[0] = sequence.offset;

        // Store the sequence: the trailing literal run of the segment, plus
        // the LDM match (wrapped as btopt-style offBase).
        let trailing = appended - internal_literal_sum;
        shared.matcher.seqs.push(CompressSeq {
            literals_length: u32::try_from(trailing).map_err(|_| Error::InvalidBlock)?,
            off_base: offset_to_offbase(sequence.offset),
            match_length: sequence.match_length,
        });

        ip += sequence.match_length as usize;
    }

    // Fill the tables for the block compressor and compress the last literals.
    limit_table_update(&mut next_to_update, ip);
    fill_fast_tables(
        strategy,
        frame,
        next_to_update,
        ip,
        params,
        &mut shared.matcher.hash_long,
        &mut shared.matcher.hash_small,
        &mut shared.matcher.hash_fast,
    )?;
    if ip < iend {
        call_block_compressor(
            strategy,
            frame,
            ip,
            iend,
            params,
            shared,
            workspace,
            max_block_size,
            &mut rep,
            &mut next_to_update,
            prefix_len,
            row_enabled,
        )?;
    }

    shared.ldm_next_to_update = next_to_update;
    shared.ldm_rep = rep;

    Ok(())
}

/// Runs the strategy for one segment. Returns `(bytes_appended,
/// internal_literal_sum)`: the total literal bytes the segment call added to
/// `shared.matcher.literals_buf` and the sum of the internal sequences'
/// `literals_length` (the difference is the trailing literal run).
///
/// Fast/DFast/greedy/lazy/lazy2/btlazy2 strategies write directly into
/// `shared.matcher.literals_buf` / `shared.matcher.seqs`. `DFast` clears the
/// output buffers at the start of the call, so it is handed per-segment temp
/// buffers and the results are appended by the wrapper afterwards.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the per-segment block-compressor plumbing"
)]
#[expect(
    clippy::too_many_lines,
    reason = "per-strategy dispatch kept inline to mirror C's ZSTD_selectBlockCompressor"
)]
fn call_block_compressor(
    strategy: Strategy,
    frame: &[u8],
    seg_start: usize,
    seg_end: usize,
    params: &CParams,
    shared: &mut FrameShared,
    workspace: &mut CompressWorkspace,
    max_block_size: usize,
    rep: &mut RepStartType,
    next_to_update: &mut usize,
    prefix_len: usize,
    row_enabled: bool,
) -> Result<(usize, usize), Error> {
    if seg_start >= seg_end {
        return Ok((0, 0));
    }
    let literals_before = shared.matcher.literals_buf.len();
    let seqs_before = shared.matcher.seqs.len();
    match strategy {
        Strategy::Fast => {
            shared.fast.rep_offset = [rep[0], rep[1]];
            fast_sequences(
                crate::compress::strategy::fast::FastSegmentInput {
                    frame,
                    block_start: seg_start,
                    block_end: seg_end,
                    prefix_len,
                    params,
                    table: &mut shared.matcher.hash_fast,
                    state: &mut shared.fast,
                },
                &mut shared.matcher.literals_buf,
                &mut shared.matcher.seqs,
            )?;
            rep[0] = shared.fast.rep_offset[0];
            rep[1] = shared.fast.rep_offset[1];
        }
        Strategy::DFast => {
            shared.dfast.offset = [rep[0], rep[1], rep[2]];
            let mut temp_literals = Vec::new();
            let mut temp_seqs = Vec::new();
            double_fast_sequences(
                crate::compress::strategy::double_fast::DoubleFastSegmentInput {
                    data: frame,
                    block_start: seg_start,
                    block_end: seg_end,
                    prefix_len,
                    params,
                    long_table: &mut shared.matcher.hash_long,
                    small_table: &mut shared.matcher.hash_small,
                    shared: &mut shared.dfast,
                    max_block_size,
                    entropy: &mut workspace.entropy,
                    seq_scratch: &mut workspace.sequences,
                    probe_body: &mut workspace.block.probe_body,
                },
                &mut temp_literals,
                &mut temp_seqs,
            )?;
            let internal_literal_sum: usize =
                temp_seqs.iter().map(|s| s.literals_length as usize).sum();
            shared
                .matcher
                .literals_buf
                .extend_from_slice(&temp_literals);
            rep[0] = shared.dfast.offset[0];
            rep[1] = shared.dfast.offset[1];
            shared.matcher.seqs.extend(temp_seqs);
            return Ok((temp_literals.len(), internal_literal_sum));
        }
        Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2 | Strategy::BtLazy2 => {
            if row_enabled
                && matches!(
                    strategy,
                    Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
                )
            {
                // Row-based matchfinder (6.8.8.7d/8d): absolute positions,
                // persisted hash_table, wrapper-owned rep/next_to_update.
                match strategy {
                    Strategy::Greedy => greedy_row_sequences(
                        crate::compress::strategy::RowSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table: &mut shared.matcher.hash_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    Strategy::Lazy => lazy_row_sequences(
                        crate::compress::strategy::RowSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table: &mut shared.matcher.hash_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    Strategy::Lazy2 => lazy2_row_sequences(
                        crate::compress::strategy::RowSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table: &mut shared.matcher.hash_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    _ => unreachable!("btlazy2 is column-only (row matchfinder not supported)"),
                }
            } else {
                let hash_table = &mut shared.matcher.hash_table;
                let chain_table = &mut shared.matcher.chain_table;
                match strategy {
                    Strategy::Greedy => greedy_sequences(
                        crate::compress::strategy::ColumnSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table,
                            chain_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    Strategy::Lazy => lazy_sequences(
                        crate::compress::strategy::ColumnSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table,
                            chain_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    Strategy::Lazy2 => lazy2_sequences(
                        crate::compress::strategy::ColumnSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table,
                            chain_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                    _ => btlazy2_sequences(
                        crate::compress::strategy::ColumnSegmentInput {
                            frame,
                            start: seg_start,
                            end: seg_end,
                            prefix_len,
                            rep,
                            next_to_update,
                            params,
                            hash_table,
                            chain_table,
                        },
                        &mut shared.matcher.literals_buf,
                        &mut shared.matcher.seqs,
                    )?,
                }
            }
        }
        _ => return Err(Error::InvalidBlock),
    }
    let appended = shared.matcher.literals_buf.len() - literals_before;
    let internal_literal_sum: usize = shared
        .matcher
        .seqs
        .iter()
        .skip(seqs_before)
        .map(|s| s.literals_length as usize)
        .sum();
    Ok((appended, internal_literal_sum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::block::build_sequences;
    use crate::compress::ldm::generate::RawSeq;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::workspace::CompressWorkspace;

    /// TDD: the MT+LDM wrapper (external-sequence store) must be dispatched for
    /// column-based strategies (Greedy/Lazy/Lazy2/BtLazy2), not only Fast/DFast.
    /// Before the fix, `build_sequences` ignores the external store for Greedy and
    /// falls through to the plain greedy path (store.pos stays 0).
    #[test]
    fn build_sequences_dispatches_greedy_with_external_seqs() {
        let frame: Vec<u8> = (0..4096usize)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

        // Fabricated external store: one literal/match pair covering bytes 0..40.
        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(
            &frame,
            0,
            frame.len(),
            params,
            &mut shared,
            &mut workspace,
            1 << 17,
            Some(&mut store),
        )
        .expect("greedy + external seqs must succeed");

        assert!(
            store.pos > 0,
            "external sequence store must be consumed by the LDM wrapper"
        );
        assert!(
            !shared.matcher.seqs.is_empty(),
            "LDM wrapper must push the LDM match sequence"
        );
    }
}

#[cfg(test)]
mod row_dispatch_tests {
    use super::*;
    use crate::common::REP_START;
    use crate::compress::block::build_sequences;
    use crate::compress::ldm::generate::RawSeq;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::workspace::CompressWorkspace;

    // 6.8.8.7d: W17 auto-mode greedy in the LDM wrapper must dispatch the
    // row-based compressor and produce output covering the segment.
    #[test]
    fn ldm_w17_auto_dispatches_row_greedy_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(
            &frame,
            0,
            frame.len(),
            params,
            &mut shared,
            &mut workspace,
            1 << 17,
            Some(&mut store),
        )
        .expect("LDM W17 auto-mode greedy must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }

    // 6.8.8.8d: W17 auto-mode Lazy and Lazy2 in the LDM wrapper must dispatch
    // the row-based compressors and produce output covering the segment.
    #[test]
    fn ldm_w17_auto_dispatches_row_lazy_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(
            &frame,
            0,
            frame.len(),
            params,
            &mut shared,
            &mut workspace,
            1 << 17,
            Some(&mut store),
        )
        .expect("LDM W17 auto-mode Lazy must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }

    #[test]
    fn ldm_w17_auto_dispatches_row_lazy2_and_covers_segment() {
        let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy2);

        let mut store = RawSeqStore::default();
        store.seq.push(RawSeq {
            offset: 1000,
            lit_length: 8,
            match_length: 32,
        });
        store.capacity = 1;

        let mut shared = FrameShared {
            ldm_rep: REP_START,
            ..FrameShared::default()
        };

        let mut workspace = CompressWorkspace::new();
        build_sequences(
            &frame,
            0,
            frame.len(),
            params,
            &mut shared,
            &mut workspace,
            1 << 17,
            Some(&mut store),
        )
        .expect("LDM W17 auto-mode Lazy2 must succeed");

        assert!(store.pos > 0, "external sequence store must be consumed");
        let lit_bytes: usize = shared.matcher.literals_buf.len();
        let match_bytes: usize = shared
            .matcher
            .seqs
            .iter()
            .map(|s| s.match_length as usize)
            .sum();
        assert!(
            lit_bytes + match_bytes >= frame.len() - 8,
            "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
            len = frame.len()
        );
    }
}
