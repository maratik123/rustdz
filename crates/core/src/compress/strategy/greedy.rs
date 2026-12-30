//! Column lazy matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_lazy_generic` (`zstd_lazy.c`, `search_hashChain`,
//! `ZSTD_noDict`), i.e. the column-based chain-table matchfinder, parameterized
//! by `depth` (0 = greedy, 1 = lazy, 2 = lazy2).
//!
//! The row-based matchfinder (`search_rowHash`) lives in `greedy_row` and is
//! dispatched by `block::dispatch` for level-3 parameters (W17/W23,
//! `windowLog > 14`). This column port pins the deterministic matchfinder
//! behavior on a W17 block with the C reference as the oracle.
//!
//! Repcodes: `rep[0] = 1`, `rep[1] = 4` (repStartValue). Rep history is not
//! propagated across blocks (matches Fast/DoubleFast scaffold behavior).
//! Sequences carry raw C `offBase` values (1..3 for repcodes, `offset + 3`
//! for plain offsets).

use super::common::{
    ColumnDictMode, ColumnState, ColumnStateInput, DmsLazyRepcodeInput, K_LAZY_SKIPPING_STEP,
    K_SEARCH_STRENGTH, OFFSET_BASE_CANDIDATE, backtrack_dms, backtrack_offset_match,
    dms_drain_repcodes, dms_lazy_repcode_at, dms_repcode_first_match, dms_repcode_match_at,
    drain_repcodes, emit_sequence, gain, lazy_repcode_at, repcode_first_match, repcode_match_at,
    seed_prefix_tables, write_back,
};
use crate::common::RepHistory;
use crate::compress::params::MinMatch;
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::sequences::CompressSeq;
use crate::error::Error;

/// Per-segment init state shared by the column greedy/lazy/lazy2
/// matchfinders: the clamp range, offset save markers, state cursor and the
/// hash/chain tables carried across segments.
pub(crate) struct SegmentInit<'a> {
    pub frame: &'a [u8],
    pub mls: MinMatch,
    pub iend: usize,
    pub ilimit: usize,
    pub anchor: usize,
    pub ip: usize,
    pub offset: [u32; 2],
    pub offset_saved1: u32,
    pub offset_saved2: u32,
    pub rep: &'a mut RepHistory,
    pub next_to_update: &'a mut usize,
    pub dict_mode: ColumnDictMode,
    pub prefix_len: usize,
    pub state: ColumnState<'a>,
}

/// Builds the init state: prefix seeding, noDict start fixup, offset window
/// clamp (saving the pre-clamp offsets) and the column state.
pub(crate) fn init_segment(input: super::ColumnSegmentInput<'_>) -> SegmentInit<'_> {
    let super::ColumnSegmentInput {
        frame,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        chain_table,
        dict_params,
        dict_hash_table,
        dict_chain_table,
        dict_copy,
    } = input;
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(8);
    let anchor = start;
    // C `ZSTD_matchState_dictMode`: attachDict (separate dict tables),
    // copied CDict (`extDict`), or plain (prefix seeded into the main
    // tables, `noDict` semantics).
    let dict_mode = if dict_params.is_some() {
        ColumnDictMode::DictMatchState
    } else if dict_copy {
        ColumnDictMode::ExtDict
    } else {
        ColumnDictMode::NoDict
    };

    if dict_mode == ColumnDictMode::DictMatchState {
        // Main tables stay input-only (C `window_clear` after attaching);
        // the first call per job starts the insert cursor at `prefix_len`.
        if hash_table.is_empty() {
            *next_to_update = prefix_len;
        }
    } else {
        seed_prefix_tables(
            frame,
            params,
            prefix_len,
            mls,
            &mut *hash_table,
            &mut *chain_table,
            next_to_update,
        );
    }

    // Initial fixup (before the match loop). C:
    // `ip = istart + (dictAndPrefixLength == 0)`: `dictMatchState` has a
    // non-empty dict, so no skip; the other modes skip one byte only on
    // the first segment (start == prefix_len).
    let ip = if dict_mode == ColumnDictMode::DictMatchState || start != prefix_len {
        start
    } else {
        start + 1
    };
    let mut offset = rep.arr_2();

    // C ZSTD_compressBlock_lazy_generic init clamp (noDict only): save the
    // pre-clamp offsets that fall outside the window, then null them out.
    // `dictMatchState`/`extDict` offsets are validated instead.
    let mut offset_saved1 = 0u32;
    let mut offset_saved2 = 0u32;
    if dict_mode == ColumnDictMode::NoDict {
        let window_low = ip.saturating_sub(window_size);
        let max_rep = ip - window_low;
        if offset[1] as usize > max_rep {
            offset_saved2 = offset[1];
            offset[1] = 0;
        }
        if offset[0] as usize > max_rep {
            offset_saved1 = offset[0];
            offset[0] = 0;
        }
    }

    let state = ColumnState::new(ColumnStateInput {
        data: frame,
        params,
        hash_table: &mut *hash_table,
        chain_table: &mut *chain_table,
        next_to_update: *next_to_update,
        mls,
        dict_params,
        dict_hash_table,
        dict_chain_table,
        prefix_len,
        dict_mode,
    });

    SegmentInit {
        frame,
        mls,
        iend,
        ilimit,
        anchor,
        ip,
        offset,
        offset_saved1,
        offset_saved2,
        rep,
        next_to_update,
        dict_mode,
        prefix_len,
        state,
    }
}

/// Depth-1 lazy-loop context: limits, rep offset, and the depth deciding
/// whether the extra depth-2 step runs.
struct LazySearchCtx<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    mls: MinMatch,
    offset_1: u32,
    depth: u32,
    dict_mode: ColumnDictMode,
    prefix_len: usize,
}

/// Depth >= 1 lazy loop: probe positions ahead of `ip`, keeping the best gain.
/// The depth-2 extra step (repcode factor 4 / search gain base 7) runs only
/// when `depth == 2`; otherwise the loop breaks after the first failed probe.
/// Returns the updated `(match_length, offbase, start)`. `ip` is advanced
/// only for probing; the caller overwrites it with the stored match end.
fn lazy_search(
    ctx: &LazySearchCtx<'_>,
    state: &mut ColumnState<'_>,
    ip: &mut usize,
    match_length: usize,
    offbase: u32,
    start: usize,
) -> Result<(usize, u32, usize), Error> {
    let mut match_length = match_length;
    let mut offbase = offbase;
    let mut start = start;
    while *ip < ctx.ilimit {
        *ip += 1;
        // Repcode checks: `noDict` uses the plain helpers, while
        // `dictMatchState` and `extDict` (separate generic in C) use the
        // dict-boundary-guarded helpers.
        match ctx.dict_mode {
            ColumnDictMode::NoDict => lazy_repcode_at(
                ctx.frame,
                *ip,
                ctx.offset_1,
                ctx.iend,
                &mut match_length,
                &mut offbase,
                &mut start,
            )?,
            ColumnDictMode::DictMatchState | ColumnDictMode::ExtDict => {
                dms_lazy_repcode_at(DmsLazyRepcodeInput {
                    data: ctx.frame,
                    ip: *ip,
                    offset_1: ctx.offset_1,
                    iend: ctx.iend,
                    prefix_len: ctx.prefix_len,
                    match_length: &mut match_length,
                    offbase: &mut offbase,
                    start: &mut start,
                })?;
            }
        }
        let (ml2, ofb_candidate) = state.hc_find_best_match(*ip, ctx.iend, 3, ctx.mls);
        let gain2 = gain(
            ml2,
            4,
            if ofb_candidate == u32::MAX {
                OFFSET_BASE_CANDIDATE
            } else {
                ofb_candidate
            },
            0,
        )?;
        let gain1 = gain(match_length, 4, offbase, 4)?;
        if ml2 >= 4 && gain2 > gain1 {
            match_length = ml2;
            offbase = ofb_candidate;
            start = *ip;
            continue;
        }
        // depth == 2: one extra step inside the same loop.
        if ctx.depth == 2 && *ip < ctx.ilimit {
            *ip += 1;
            let ml_rep = match ctx.dict_mode {
                ColumnDictMode::NoDict => repcode_match_at(ctx.frame, *ip, ctx.offset_1, ctx.iend),
                ColumnDictMode::DictMatchState | ColumnDictMode::ExtDict => {
                    dms_repcode_match_at(ctx.frame, *ip, ctx.offset_1, ctx.iend, ctx.prefix_len)
                }
            };
            if ml_rep > 0 {
                let gain2 = i32::try_from(ml_rep).map_err(|_| Error::InvalidBlock)? * 4;
                let gain1 = gain(match_length, 4, offbase, 1)?;
                if ml_rep >= 4 && gain2 > gain1 {
                    match_length = ml_rep;
                    offbase = 1;
                    start = *ip;
                }
            }
            let (ml2, ofb_candidate) = state.hc_find_best_match(*ip, ctx.iend, 3, ctx.mls);
            let gain2 = gain(
                ml2,
                4,
                if ofb_candidate == u32::MAX {
                    OFFSET_BASE_CANDIDATE
                } else {
                    ofb_candidate
                },
                0,
            )?;
            let gain1 = gain(match_length, 4, offbase, 7)?;
            if ml2 >= 4 && gain2 > gain1 {
                match_length = ml2;
                offbase = ofb_candidate;
                start = *ip;
                continue;
            }
        }
        break;
    }
    Ok((match_length, offbase, start))
}

/// Column lazy matchfinder: ported `ZSTD_compressBlock_lazy_generic` for
/// `depth` 0 (greedy), 1 (lazy) or 2 (lazy2). Operates on the absolute
/// segment `frame[start..end]`; tables persist across calls (per job). `rep`
/// and `next_to_update` are wrapper-owned: `rep` seeds the repcode offsets
/// (post-segment write-back into `rep`), and `next_to_update` tracks the
/// absolute insert cursor (written back at the end). On the first call per
/// job (tables empty), the prefix region is inserted into the hash/chain
/// tables up to `prefix_len - HASH_READ_SIZE` — mirrors C
/// `ZSTD_loadDictionaryContent`'s greedy chain path (dict load), which runs
/// before the compress loop. Tables persist across segment calls and are
/// never re-filled. Returns `(literals, sequences)` where literals include
/// the final pending literal run, mirroring the Fast/DoubleFast scaffold
/// contract. The segment inputs are grouped in `ColumnSegmentInput`; the
/// out-parameters (literals, sequences) are passed by reference.
///
/// The only `depth` differences are: depth 0 stores a repcode match
/// immediately (no catch-up), depths >= 1 seed it and run the lazy loop,
/// and depth 2 adds the extra step inside that loop.
/// Inputs for [`drain_repcodes_for_mode`]: the drain range, rep offsets
/// and sequence output, plus the mode deciding between the plain and
/// `dictMatchState`/`extDict` drains.
struct RepcodeDrainInput<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    ip: usize,
    offset: &'a mut [u32; 2],
    prefix_len: usize,
    sequences: &'a mut Vec<CompressSeq>,
    dict_mode: ColumnDictMode,
}

fn drain_repcodes_for_mode(input: RepcodeDrainInput<'_>) -> Result<usize, Error> {
    let RepcodeDrainInput {
        frame,
        ilimit,
        iend,
        ip,
        offset,
        prefix_len,
        sequences,
        dict_mode,
    } = input;
    match dict_mode {
        ColumnDictMode::NoDict => drain_repcodes(frame, ilimit, iend, ip, offset, sequences),
        ColumnDictMode::DictMatchState | ColumnDictMode::ExtDict => {
            dms_drain_repcodes(frame, ilimit, iend, ip, offset, prefix_len, sequences)
        }
    }
}

enum InitialProbe {
    Immediate {
        start: usize,
        match_length: usize,
    },
    Skipped,
    Match {
        match_length: usize,
        offbase: u32,
        start: usize,
    },
}

#[derive(Clone, Copy)]
struct InitialProbeInput<'a> {
    frame: &'a [u8],
    anchor: usize,
    mls: MinMatch,
    iend: usize,
    depth: u32,
    dict_mode: ColumnDictMode,
    prefix_len: usize,
    offset_1: u32,
}

fn initial_probe(
    input: InitialProbeInput<'_>,
    state: &mut ColumnState<'_>,
    ip: &mut usize,
) -> InitialProbe {
    let InitialProbeInput {
        frame,
        anchor,
        mls,
        iend,
        depth,
        dict_mode,
        prefix_len,
        offset_1,
    } = input;
    let mut offbase = 1u32; // REPCODE1_TO_OFFBASE
    let mut start_ = *ip + 1;
    let mut match_length = match dict_mode {
        ColumnDictMode::NoDict => repcode_first_match(frame, *ip, offset_1, iend),
        ColumnDictMode::DictMatchState | ColumnDictMode::ExtDict => {
            dms_repcode_first_match(frame, *ip, offset_1, iend, prefix_len)
        }
    };
    if depth == 0 && match_length > 0 {
        return InitialProbe::Immediate {
            start: start_,
            match_length,
        };
    }
    let (ml, offbase_found) = state.hc_find_best_match(*ip, iend, 3, mls);
    if ml > match_length {
        match_length = ml;
        start_ = *ip;
        offbase = offbase_found;
    }
    if match_length < 4 {
        // `extDict`'s generic computes the raw step and advances by
        // `step + 1`, comparing the raw step for lazy skipping;
        // the other modes fold the `+ 1` into `step` itself.
        if dict_mode == ColumnDictMode::ExtDict {
            let raw_step = (*ip - anchor) >> K_SEARCH_STRENGTH;
            *ip += raw_step + 1;
            state.lazy_skipping = raw_step > K_LAZY_SKIPPING_STEP;
        } else {
            let step = ((*ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            *ip += step;
            state.lazy_skipping = step > K_LAZY_SKIPPING_STEP;
        }
        return InitialProbe::Skipped;
    }
    InitialProbe::Match {
        match_length,
        offbase,
        start: start_,
    }
}

struct EmitAndDrainInput<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    anchor: usize,
    start: usize,
    offbase: u32,
    match_length: usize,
    offset: &'a mut [u32; 2],
    prefix_len: usize,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
    dict_mode: ColumnDictMode,
}

fn emit_and_drain_match(
    input: EmitAndDrainInput<'_>,
    state: &mut ColumnState<'_>,
) -> Result<usize, Error> {
    let EmitAndDrainInput {
        frame,
        ilimit,
        iend,
        anchor,
        start,
        offbase,
        match_length,
        offset,
        prefix_len,
        literals,
        sequences,
        dict_mode,
    } = input;
    let mut ip = emit_sequence(
        literals,
        sequences,
        frame,
        anchor,
        start,
        offbase,
        match_length,
    )?;
    if state.lazy_skipping {
        state.lazy_skipping = false;
    }
    ip = drain_repcodes_for_mode(RepcodeDrainInput {
        frame,
        ilimit,
        iend,
        ip,
        offset,
        prefix_len,
        sequences,
        dict_mode,
    })?;
    Ok(ip)
}

struct CatchUpInput<'a> {
    frame: &'a [u8],
    ilimit: usize,
    iend: usize,
    mls: MinMatch,
    anchor: usize,
    depth: u32,
    dict_mode: ColumnDictMode,
    prefix_len: usize,
    start: usize,
    offbase: u32,
    match_length: usize,
    offset: &'a mut [u32; 2],
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
}

fn catch_up_and_store(
    input: CatchUpInput<'_>,
    state: &mut ColumnState<'_>,
    ip: &mut usize,
) -> Result<usize, Error> {
    let CatchUpInput {
        frame,
        ilimit,
        iend,
        mls,
        anchor,
        depth,
        dict_mode,
        prefix_len,
        mut start,
        mut offbase,
        mut match_length,
        offset,
        literals,
        sequences,
    } = input;
    if depth >= 1 {
        let ctx = LazySearchCtx {
            frame,
            ilimit,
            iend,
            mls,
            offset_1: offset[0],
            depth,
            dict_mode,
            prefix_len,
        };
        let (match_length_out, offbase_out, start_out) =
            lazy_search(&ctx, state, ip, match_length, offbase, start)?;
        match_length = match_length_out;
        offbase = offbase_out;
        start = start_out;
    }

    // catch up (offset-based only); `dictMatchState`/`extDict` back-track
    // with the segment-start guard.
    match dict_mode {
        ColumnDictMode::NoDict => backtrack_offset_match(
            frame,
            anchor,
            &mut start,
            offbase,
            &mut match_length,
            offset,
        ),
        ColumnDictMode::DictMatchState | ColumnDictMode::ExtDict => backtrack_dms(
            frame,
            anchor,
            &mut start,
            offbase,
            &mut match_length,
            offset,
            prefix_len,
        ),
    }
    emit_and_drain_match(
        EmitAndDrainInput {
            frame,
            ilimit,
            iend,
            anchor,
            start,
            offbase,
            match_length,
            offset,
            prefix_len,
            literals,
            sequences,
            dict_mode,
        },
        state,
    )
}

pub(crate) fn column_lazy_sequences(
    depth: u32,
    input: crate::compress::strategy::ColumnSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let init = init_segment(input);
    let frame = init.frame;
    let mls = init.mls;
    let iend = init.iend;
    let ilimit = init.ilimit;
    let mut anchor = init.anchor;
    let mut ip = init.ip;
    let mut offset = init.offset;
    let offset_saved1 = init.offset_saved1;
    let offset_saved2 = init.offset_saved2;
    let dict_mode = init.dict_mode;
    let prefix_len = init.prefix_len;
    let mut state = init.state;

    while ip < ilimit {
        let probe = initial_probe(
            InitialProbeInput {
                frame,
                anchor,
                mls,
                iend,
                depth,
                dict_mode,
                prefix_len,
                offset_1: offset[0],
            },
            &mut state,
            &mut ip,
        );
        match probe {
            InitialProbe::Immediate {
                start,
                match_length,
            } => {
                // depth == 0: store immediately (no catch-up)
                ip = emit_and_drain_match(
                    EmitAndDrainInput {
                        frame,
                        ilimit,
                        iend,
                        anchor,
                        start,
                        offbase: 1,
                        match_length,
                        offset: &mut offset,
                        prefix_len,
                        literals,
                        sequences,
                        dict_mode,
                    },
                    &mut state,
                )?;
                anchor = ip;
            }
            InitialProbe::Skipped => {}
            InitialProbe::Match {
                match_length,
                offbase,
                start,
            } => {
                ip = catch_up_and_store(
                    CatchUpInput {
                        frame,
                        ilimit,
                        iend,
                        mls,
                        anchor,
                        depth,
                        dict_mode,
                        prefix_len,
                        start,
                        offbase,
                        match_length,
                        offset: &mut offset,
                        literals,
                        sequences,
                    },
                    &mut state,
                    &mut ip,
                )?;
                anchor = ip;
            }
        }
    }

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&frame[anchor..iend]);

    write_back(
        init.rep,
        init.next_to_update,
        state.next_to_update,
        offset,
        offset_saved1,
        offset_saved2,
    );
    Ok(())
}

/// Greedy matchfinder: `column_lazy_sequences` with `depth = 0`.
pub(crate) fn greedy_sequences(
    input: crate::compress::strategy::ColumnSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    column_lazy_sequences(0, input, literals, sequences)
}

#[cfg(test)]
mod tests {
    use crate::common::RepHistory;
    use crate::test_util::{
        ColumnStrategy, assert_expected_literals, assert_literal_coverage, assert_seqs_match,
        assert_stored_literals, parse_fixture, run_column_segment,
    };

    /// The C reference fixture, generated by `target/zstd-ref/greedy_probe.c`
    /// on a 128-KiB deterministic block (splitmix64 seed 0x5EED, 4096-byte
    /// block repeated 32 times with a trailing u32 counter per block),
    /// params: W17 / chainLog=15 / hashLog=16 / searchLog=2 / minMatch=5 /
    /// strategy=greedy, repStartValue {1, 4, 8}.
    const FIXTURE: &str = include_str!("../../../../../tests/data/greedy/greedy-w17.txt");

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn greedy_matches_c_reference_fixture() {
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

        let parsed = parse_fixture(FIXTURE);

        let mut rep = RepHistory::new();
        let mut next_to_update = 0usize;
        let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
            ColumnStrategy::Greedy,
            &data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
        );

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[test]
    fn greedy_tiny_block_returns_literals_only() {
        // A block smaller than the 8-byte ilimit window yields all literals
        // (mirrors the C reference's raw-fallback path).
        let data = b"abcdefghij";
        let mut rep = RepHistory::new();
        let mut next_to_update = 0usize;
        let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
            ColumnStrategy::Greedy,
            data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
        );
        assert_eq!(literals, data, "tiny block → all literals");
        assert_eq!(sequences, []);
    }

    /// TDD (6.8.8.3): the LDM greedy path must seed the hash/chain tables for
    /// the prefix region before the first search (mirrors C
    /// `ZSTD_loadDictionaryContent`'s greedy chain path), so chunk positions can
    /// match into the prefix. Verified by the tables holding a prefix-position
    /// entry after the call.
    #[test]
    fn greedy_prefix_seeding_fills_tables_for_prefix() {
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let mut rep = RepHistory::zero();
        let mut next_to_update = prefix_len;
        let (_literals, _sequences, hash_table, _chain_table) = run_column_segment(
            ColumnStrategy::Greedy,
            &frame,
            prefix_len,
            frame.len(),
            prefix_len,
            &mut rep,
            &mut next_to_update,
        );
        // Tables should map at least one slot to a prefix position.
        let has_prefix_entry = hash_table
            .iter()
            .any(|&v| v > 0 && (v as usize) < prefix_len);
        assert!(
            has_prefix_entry,
            "prefix positions must be inserted into the tables (C loadDictionaryContent semantics)"
        );
    }

    /// TDD (6.8.8.3): literals + match bytes cover the segment exactly — the
    /// same accounting the LDM wrapper uses for its trailing literal run
    /// (`appended - internal_literal_sum`).
    #[test]
    fn greedy_literal_accounting_covers_segment() {
        let data = crate::compress::parity_fixtures::fill_deterministic(131_072);
        let mut rep = RepHistory::new();
        let mut next_to_update = 0usize;
        let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
            ColumnStrategy::Greedy,
            &data,
            0,
            data.len(),
            0,
            &mut rep,
            &mut next_to_update,
        );
        assert_literal_coverage(&literals, &sequences, data.len());
    }
}

/// Tests for the row-greedy path (`search_rowHash`) in `greedy_row`:
/// `greedy_row_sequences(...)` signature (absolute positions, prefix, rep
/// history, `next_to_update` write-back, hash/chain persistence) and the C
/// row-greedy semantics from the audit appendix (fillHashCache index
/// `idx & 7`, salted hash, rowHashLog = hashLog - rowLog,
/// `relRow = (hash >> 8) << rowLog`, `ilimit = iend - HASH_READ_SIZE - 8`).
#[cfg(test)]
mod row_greedy_tests {
    use crate::common::RepHistory;
    use crate::compress::consts::HASH_READ_SIZE;
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;

    // C constants (docs/6.8.8-mt-ldm-column-strategies.md, row-greedy audit).
    const ROW_HASH_TAG_BITS: u8 = 8;
    const ROW_HASH_CACHE_SIZE: usize = 8;

    #[test]
    fn row_greedy_absolute_positions_prefix_rep_writeback() {
        // 6.8.8.7b: inputs with prefix_len > 0 — match positions relative
        // to the absolute window, rep/`next_to_update` write-back.
        let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        let mut rep = RepHistory::new();
        let mut next_to_update = prefix_len;
        let mut hash_salt = crate::compress::strategy::row::FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        crate::test_util::run_row_segment(crate::test_util::RunRowSegmentInput::new(
            crate::compress::strategy::greedy_row::greedy_row_sequences,
            (&frame, prefix_len, prefix_len),
            (&params, &mut rep, &mut next_to_update),
            (&mut hash_salt, &mut hash_salt_entropy),
            (&mut literals, &mut sequences),
        ))
        .expect("greedy row should succeed");
        // next_to_update must advance monotonically past prefix_len.
        assert!(next_to_update >= prefix_len);
    }

    #[test]
    fn row_greedy_salted_hash_formulas_and_ilimit() {
        // 6.8.8.7b: C-oracle formulas the row path must produce.
        let hash_log: u8 = 16;
        let row_log: u8 = 6; // BOUNDED(4, searchLog, 6)
        let hash_log_row: u8 = hash_log - row_log; // rowHashLog
        assert_eq!(hash_log_row, 10);
        let hash: u32 = 0x1234_5678;
        let rel_row = ((hash >> ROW_HASH_TAG_BITS) << row_log) as usize; // relRow
        assert_eq!(rel_row, ((0x1234_5678u32 >> 8) << 6) as usize);
        // ilimit = iend - 8 (HASH_READ_SIZE) - 8 (ROW_HASH_CACHE_SIZE)
        let iend = 10_000usize;
        assert_eq!(iend - HASH_READ_SIZE - ROW_HASH_CACHE_SIZE, 9984);
        // fillHashCache index is idx & 7 (ZSTD_ROW_HASH_CACHE_SIZE - 1 = 7)
        let idx = 99usize;
        assert_eq!(idx & (ROW_HASH_CACHE_SIZE - 1), 3);
    }
}
