use super::{
    DoubleFastSegmentFlags, DoubleFastSegmentInput, DoubleFastShared, double_fast_sequences,
};
use crate::workspace::{EntropyScratch, SequenceScratch};

struct RunBlockExplicitInput<'a> {
    data: &'a [u8],
    base: usize,
    block_end: usize,
    params: &'a CParams,
    max_block_size: usize,
    shared: &'a mut DoubleFastShared,
    prev_huf: Option<&'a PrevHufTable>,
    prev_fse: &'a FseEntropy,
    first_block: bool,
}

fn run_block_explicit(input: RunBlockExplicitInput<'_>) -> (Vec<u8>, Vec<CompressSeq>) {
    let RunBlockExplicitInput {
        data,
        base,
        block_end,
        params,
        max_block_size,
        shared,
        prev_huf,
        prev_fse,
        first_block,
    } = input;
    let mut entropy = EntropyScratch::default();
    let mut sequences_scratch = SequenceScratch::default();
    let mut long_table = Vec::new();
    let mut small_table = Vec::new();
    let mut dict_long_table = Vec::new();
    let mut dict_small_table = Vec::new();
    let mut probe_body = Vec::new();
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    double_fast_sequences(
        DoubleFastSegmentInput {
            data,
            block_start: base,
            block_end,
            prefix_len: 0usize,
            params,
            long_table: &mut long_table,
            small_table: &mut small_table,
            shared,
            max_block_size,
            entropy: &mut entropy,
            seq_scratch: &mut sequences_scratch,
            probe_body: &mut probe_body,
            prev_huf,
            prev_fse,
            flags: DoubleFastSegmentFlags {
                first_block,
                dict_prefix: false,
                attach: false,
            },
            dict_params: None,
            dict_long_table: &mut dict_long_table,
            dict_small_table: &mut dict_small_table,
            input_wrap: false,
        },
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    (literals, sequences)
}

fn run_block(
    data: &[u8],
    base: usize,
    block_end: usize,
    params: &CParams,
    max_block_size: usize,
    shared: &mut DoubleFastShared,
) -> (Vec<u8>, Vec<CompressSeq>) {
    run_block_explicit(RunBlockExplicitInput {
        data,
        base,
        block_end,
        params,
        max_block_size,
        shared,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        first_block: base == 0,
    })
}

use super::{DoubleFastInitInput, dict_long_lookup, dict_small_lookup, init_double_fast_state};
use crate::common::{REP_START, RepStartType};
use crate::compress::block::{EncodeBodyCtx, PrevHufTable, encode_compressed_body, max_block_size};
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::{CParams, MinMatch, ParamOverrides, params_for_level_and_size};
use crate::compress::sequences::{CompressSeq, FseEntropy, RepeatMode, demote_offcode_repeat_mode};
use crate::compress::split_plan::optimal_block_size;
use crate::parameters::Strategy;
use crate::test_util::text_data;
use std::num::NonZeroU8;

/// Repeats a short plain-text signature so the matcher finds a plain
/// match during the block.
fn repeat_data(n: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(n);
    let pattern = b"the quick brown fox jumps over the lazy dog\n";
    while buf.len() < n {
        buf.extend_from_slice(pattern);
    }
    buf.truncate(n);
    buf
}

/// Derive the entropy tables `finish_compressed` would carry forward
/// after encoding a block: a fresh Huffman table as `Check`, and the
/// next FSE state demoted (`Valid -> Check` for offcode).
fn carried_tables(
    data: &[u8],
    base: usize,
    block_end: usize,
    literals: &[u8],
    sequences: &[CompressSeq],
    params: CParams,
) -> (Option<PrevHufTable>, FseEntropy) {
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let section = encode_compressed_body(
        &data[base..block_end],
        literals,
        sequences,
        &mut body,
        EncodeBodyCtx {
            params,
            prev_huf: None,
            prev_fse: &FseEntropy::default(),
            max_block_size: 131_072,
            entropy: &mut entropy,
            sequences: &mut seq_scratch,
        },
    )
    .unwrap();
    let mut fse = FseEntropy::default();
    if let Some(next) = section.next_fse {
        fse = next;
        demote_offcode_repeat_mode(&mut fse);
    }
    (
        section.fresh_table.map(|table| PrevHufTable {
            table,
            repeat_mode: RepeatMode::Check,
        }),
        fse,
    )
}

/// Init state with offsets far beyond the window, forcing the init clamp.
/// Block: single block starting at 0.
fn clamped_shared(offset: [u32; 2]) -> DoubleFastShared {
    let mut shared = DoubleFastShared::default();
    shared.offset[0] = offset[0];
    shared.offset[1] = offset[1];
    shared
}

/// Block clamped at init with a plain match found: `_cleanup` rotation must
/// move the saved `offset_1` into `offsetSaved2` (C zstd_double_fast.c:241-251).
#[test]
fn rotation_of_saved_offsets_after_clamped_init_match() {
    let n = 8192usize;
    let data = repeat_data(n);
    let params = params_for_level_and_size(
        3,
        n as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = clamped_shared([5000, 3000]);
    let (_out_literals, _out_sequences) =
        run_block(&data, 0, data.len(), &params, 131_072usize, &mut shared);
    // After _cleanup rotation: saved1 (5000) must have been rotated into
    // saved2, replacing the clamped offset_2 (3000).
    assert_eq!(shared.offset_saved[0], 5000, "saved offset_1 must survive");
    assert_eq!(
        shared.offset_saved[1], 5000,
        "offsetSaved2 must be rotated from offsetSaved1 when offset_1 became valid (C _cleanup)"
    );
}

/// Saved offsets are block-local (C init seeds them with 0). A previous
/// block's clamped saved offset must NOT leak into the next block's rotation.
#[test]
fn saved_offsets_do_not_leak_across_blocks() {
    let n = 8192usize;
    let data = repeat_data(n);
    let params = params_for_level_and_size(
        3,
        n as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    // Block 1: clamped offset_1, no sequences emitted (no matches at pos 0
    // because the block starts at 0 and max_rep is 1).
    let mut shared = clamped_shared([5000, 3000]);
    // Block 1: clamped offsets; data = repeat_data repeats 1KB patterns, so it
    // finds a match (this block is raw-fallback-safe: we don't care about compression).
    let (_out_literals, _out_sequences) =
        run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
    assert!(
        shared.offset_saved[0] > 0,
        "block 1 must have saved its clamped offset_1 (test scenario invalid)"
    );
    // Block 2: genuine continuation (block_start=4096) with offsets 0 at init —
    // no clamp, no matches from the next 4096 bytes.
    shared.offset[0] = 0;
    shared.offset[1] = 0;
    let mut block2_shared = shared;
    let (_out_literals, _out_sequences) =
        run_block(&data, 4096, 8192, &params, 131_072usize, &mut block2_shared);
    assert_eq!(
        block2_shared.offset_saved[0], 0,
        "previous block\'s saved offset must not leak into block 2's init"
    );
}

/// The probe in `finish_block` must not advance the retained history for
/// an RLE block: `finish_compressed` promotes a non-first all-identical
/// block with a small encoded section to RLE and resets `dRep` to its
/// original value (C `zstd_compress.c:4102-4133`). The all-`A` second
/// block emits a plain sequence that would advance `dRep` if it were
/// compressed, so the history must stay at the post-first-block value.
#[test]
fn probe_does_not_advance_history_on_rle_block() {
    let mut data = repeat_data(4096);
    data.extend_from_slice(&[b'A'; 1000]);
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared::default();
    run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
    let before = shared.offset;
    let (_literals, sequences) = run_block(&data, 4096, 5096, &params, 131_072usize, &mut shared);
    assert_ne!(
        sequences,
        Vec::<CompressSeq>::new(),
        "RLE fixture must emit a sequence that would advance dRep if compressed"
    );
    assert_eq!(
        shared.offset[..2],
        before[..2],
        "RLE block must reset dRep to its original value, not advance it"
    );
}

/// The probe in `finish_block` must not advance the retained history for
/// a raw-fallback block: `finish_compressed` emits raw when the encoded
/// section does not beat `data.len() - min_gain`, and `encode_compressed_body`
/// still returns `Ok` via `raw_fallback_section`. The fixture has one
/// plain match (offset 400) amid otherwise incompressible bytes, so a
/// compressed classification would advance `dRep` away from the initial
/// `REP_START` history.
#[test]
fn probe_does_not_advance_history_on_raw_block() {
    let mut data = Vec::new();
    let mut state: u64 = 0x1234_5678_9abc_def0;
    for _ in 0..2000 {
        state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
        data.push(u8::try_from((state >> 32) & 0xff).unwrap());
    }
    let chunk = data[100..132].to_vec();
    data[500..532].copy_from_slice(&chunk);
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared::default();
    let (_literals, sequences) =
        run_block(&data, 0, data.len(), &params, 131_072usize, &mut shared);
    assert_ne!(
        sequences,
        Vec::<CompressSeq>::new(),
        "raw fixture must emit a sequence that would advance dRep if compressed"
    );
    assert_eq!(
        shared.offset[..2],
        REP_START[..2],
        "raw block must reset dRep to its original value, not advance it"
    );
}

/// `first_block` is per-block, not per-segment: a later segment of the
/// first block (starting at `block_start != prefix_len`) must still be
/// `first_block`, so the RLE promotion suppression applies. The all-`A`
/// segment below would be classified as RLE (history kept) under the old
/// `block_start == prefix_len` proxy; with `first_block = true` it is
/// compressed and history advances to `dRep`.
#[test]
fn probe_treats_later_segment_of_first_block_as_first() {
    let mut data = repeat_data(4096);
    data.extend_from_slice(&[b'A'; 1000]);
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared::default();
    run_block(&data, 0, 4096, &params, 131_072usize, &mut shared);
    let before = shared.offset;
    let (_literals, sequences) = run_block_explicit(RunBlockExplicitInput {
        data: &data,
        base: 4096,
        block_end: 5096,
        params: &params,
        max_block_size: 131_072usize,
        shared: &mut shared,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        first_block: true,
    });
    assert_ne!(
        sequences,
        Vec::<CompressSeq>::new(),
        "first-block segment fixture must emit a sequence that would advance dRep if compressed"
    );
    assert_ne!(
        shared.offset[..2],
        before[..2],
        "later segment of the first block must be first_block: RLE suppression applies, so history advances"
    );
}

/// The probe must use the entropy tables `finish_compressed` would use
/// for the next block, not `None`/`default`: a carried Huffman table
/// (`Check`) makes the second block's encoding reuse the table
/// (no fresh tree header), so its section beats `data.len() - min_gain`
/// while the `None`/`default` probe falls back to raw
/// (`section.size = 509 >= 512 - min_gain`). The plain match in the
/// second block would advance `dRep` to `[400, 2636]` if compressed,
/// so the history must advance only when the real tables are used.
#[test]
fn probe_uses_carried_entropy_tables_to_advance_history() {
    // First block: 50% 'A' / 50% random (full range), so literals are
    // skewed enough to build a fresh Huffman table covering all symbols.
    let mut data = Vec::new();
    let mut state: u64 = 0x1234_5678_9abc_def0;
    for _ in 0..8192 {
        state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
        if state.is_multiple_of(2) {
            data.push(b'A');
        } else {
            data.push(u8::try_from((state >> 32) & 0xff).unwrap());
        }
    }
    // Second block: 500 bytes, 20% 'A', plus a 12-byte repeat of
    // bytes 100..112 (a plain match at offset 400).
    let mut second = Vec::new();
    for i in 0..500usize {
        state = state.wrapping_mul(1_000_000_009).wrapping_add(12345);
        if i.is_multiple_of(5) {
            second.push(b'A');
        } else {
            second.push(u8::try_from((state >> 32) & 0xff).unwrap());
        }
    }
    let chunk = second[100..112].to_vec();
    second.extend_from_slice(&chunk);
    data.extend_from_slice(&second);
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared::default();
    let (literals, sequences) = run_block(&data, 0, 8192, &params, 131_072usize, &mut shared);
    let (prev_huf, prev_fse) = carried_tables(&data, 0, 8192, &literals, &sequences, params);
    assert_eq!(
        prev_huf.as_ref().map(|p| p.repeat_mode),
        Some(RepeatMode::Check),
        "fixture must carry a fresh Huffman table (Check)"
    );
    let before = shared.offset;

    let mut default_shared = shared;
    let (_lit, seqs) = run_block_explicit(RunBlockExplicitInput {
        data: &data,
        base: 8192,
        block_end: 8192 + 512,
        params: &params,
        max_block_size: 131_072usize,
        shared: &mut default_shared,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        first_block: false,
    });
    assert_ne!(
        seqs,
        Vec::<CompressSeq>::new(),
        "fixture must emit a plain match that would advance dRep if compressed"
    );
    assert_eq!(
        default_shared.offset[..2],
        before[..2],
        "with None/default tables the probe must classify the block as raw and keep history"
    );

    let mut real_shared = shared;
    let (_lit, seqs) = run_block_explicit(RunBlockExplicitInput {
        data: &data,
        base: 8192,
        block_end: 8192 + 512,
        params: &params,
        max_block_size: 131_072usize,
        shared: &mut real_shared,
        prev_huf: prev_huf.as_ref(),
        prev_fse: &prev_fse,
        first_block: false,
    });
    assert_ne!(
        seqs,
        Vec::<CompressSeq>::new(),
        "fixture must emit a plain match that would advance dRep if compressed"
    );
    assert_ne!(
        real_shared.offset[..2],
        before[..2],
        "with the carried tables the probe must classify the block as compressed and advance history"
    );
    assert_eq!(
        real_shared.offset[0], 400,
        "compressed block must advance dRep to the plain match offset"
    );
}

/// Replays the sequences emitted for one block with the C reference's
/// `ZSTD_updateRep` rule (`zstd_compress_internal.h`), producing the
/// decode-simulated rep history the decoder would reconstruct at the end
/// of the block. This is what `ZSTD_seqStore_resolveOffCodes` does
/// before handing the history to the next block.
fn simulate_decode_history(sequences: &[CompressSeq], p: &mut RepStartType) {
    for seq in sequences {
        crate::compress::sequences::update_rep(
            p,
            seq.off_base,
            u32::from(seq.literals_length == 0),
        );
    }
}

/// Computes `(savings_delta, compressed)` for a block, mirroring the real frame flow:
/// on an encoding failure the real encoder falls back to a raw block, which carries
/// the literal bytes unchanged and updates no rep history (the decoder never decodes
/// a raw block, so the decode-simulated history is unchanged). Savings then is -3.
struct SavingsCtx<'a> {
    data: &'a [u8],
    base: usize,
    block_end: usize,
    literals: &'a [u8],
    sequences: &'a [CompressSeq],
    params: CParams,
    block_size: usize,
    block_size_max: usize,
}

fn block_savings_delta(ctx: &SavingsCtx<'_>) -> (isize, bool) {
    let mut body = Vec::new();
    let mut entropy = EntropyScratch::default();
    let mut sequences_scratch = SequenceScratch::default();
    let body_ctx = EncodeBodyCtx {
        params: ctx.params,
        prev_huf: None,
        prev_fse: &FseEntropy::default(),
        max_block_size: ctx.block_size_max,
        entropy: &mut entropy,
        sequences: &mut sequences_scratch,
    };
    match encode_compressed_body(
        &ctx.data[ctx.base..ctx.block_end],
        ctx.literals,
        ctx.sequences,
        &mut body,
        body_ctx,
    ) {
        Ok(section) => (
            ctx.block_size.cast_signed() - (section.size.cast_signed() + 3),
            true,
        ),
        Err(_) => (-3isize, false),
    }
}

/// Per-block record from the 2 MiB/level-3 scenario driver.
struct ScenarioBlock {
    index: usize,
    compressed: bool,
    repcodes: usize,
    plain: usize,
    shared: [u32; 2],
    decode_sim: [u32; 2],
}

/// Runs the 2 MiB/level-3 savings scenario (no raw fallback short-circuit)
/// and returns a record per block.
fn run_savings_scenario() -> Vec<ScenarioBlock> {
    let n = 2 * 1024 * 1024usize;
    let data = text_data(n);
    let params =
        params_for_level_and_size(3, n as u64, None, None, 0, ParamOverrides::default()).unwrap();
    let block_size_max = max_block_size(&params, 131_072usize);

    let mut shared = DoubleFastShared::default();
    let mut rep_dec = REP_START;
    let mut savings = 0isize;
    let mut base = 0usize;
    let mut block_index = 0usize;
    let mut blocks = Vec::new();
    while base < n {
        let rest = &data[base..];
        let block_size =
            optimal_block_size(rest, block_size_max, params.strategy, savings, 0).unwrap();
        let block_end = base + block_size;
        let (literals, sequences) =
            run_block(&data, base, block_end, &params, block_size_max, &mut shared);
        let (savings_delta, compressed) = block_savings_delta(&SavingsCtx {
            data: &data,
            base,
            block_end,
            literals: &literals,
            sequences: &sequences,
            params,
            block_size,
            block_size_max,
        });
        savings += savings_delta;
        let repcodes = sequences.iter().filter(|s| s.off_base < 4).count();
        let plain = sequences.len() - repcodes;
        if compressed {
            simulate_decode_history(&sequences, &mut rep_dec);
        }
        blocks.push(ScenarioBlock {
            index: block_index,
            compressed,
            repcodes,
            plain,
            shared: shared.rep_history(),
            decode_sim: [rep_dec[0], rep_dec[1]],
        });
        base = block_end;
        block_index += 1;
    }
    blocks
}

/// Component of the bug: the first raw-fallback block carries REPCODE1
/// sequences that the decoder never decodes. The shared history (raw matcher
/// intent) handed to block N+1 must equal the decode-simulated history retained
/// from the last compressed block. Today it does not — the matcher keeps the
/// stale raw history. The 2 MiB/level-3 fixture no longer reaches a raw-fallback
/// block (the RLE-literals fix removed the invalid-table errors), so the fallback
/// branch is exercised indirectly through `cross_block_rep_history_matches_decode_simulation`;
/// this test keeps the raw-fallback invariant for any such block that may appear.
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn repcode_resolution_diverges_from_matcher_intent_after_raw_fallback_block() {
    let blocks = run_savings_scenario();
    let Some(block) = blocks.iter().find(|b| !b.compressed) else {
        // Expected since the RLE-literals fix: no raw-fallback block in this fixture.
        return;
    };
    assert!(
        block.repcodes > 0,
        "fallback block {} must contain REPCODE1 sequences (fixture invalid)",
        block.index
    );
    assert_eq!(
        block.shared, block.decode_sim,
        "block {}: raw matcher intent=(offset={:?}) vs decode-sim={:?}",
        block.index, block.shared, block.decode_sim,
    );
}

/// Bug 3.4.1 root cause: the cross-block rep history passed to block N+1
/// (`shared.offset_1`/`offset_2`) is NOT the decode-simulated history the
/// decoder would reconstruct from block N's sequences. After each block it
/// must equal the history the decoder reconstructs from scratch.
///
/// Reproduces the exact scenario: 2 MiB compressible text at level 3.
/// Both tests here fail today: the raw-fallback block emits REPCODE1 sequences
/// the decoder never decodes, so the stale raw history is carried forward.
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn cross_block_rep_history_matches_decode_simulation() {
    let blocks = run_savings_scenario();
    let mut mismatches = Vec::new();
    let mut raw_fallback_repcodes: Vec<(usize, usize, usize)> = Vec::new();
    for block in &blocks {
        if block.shared != block.decode_sim {
            // Raw fallback: the decoder never decodes this block, so the
            // decode-simulated history is unchanged — while the matcher still
            // advanced the shared history with this block's sequences (a
            // REPCODE1 emission included).
            mismatches.push((block.index, block.shared, block.decode_sim));
        }
        if !block.compressed && block.repcodes > 0 {
            raw_fallback_repcodes.push((block.index, block.repcodes, block.plain));
        }
    }
    let detail = mismatches
        .iter()
        .map(|(i, s, d)| format!("block {i}: raw shared={s:?} vs decode-sim={d:?})"))
        .collect::<Vec<_>>()
        .join("; ");
    let fallback_detail = raw_fallback_repcodes
        .iter()
        .map(|(i, r, p)| format!("block {i} raw fallback ({r} REPCODE1 + {p} plain sequences by matcher, never decoded)"))
        .collect::<Vec<_>>()
        .join("; ");
    assert_eq!(
        mismatches,
        [],
        "cross-block rep history diverged from decode simulation: {detail}\n{fallback_detail}"
    );
}

/// L2 regression test: the double-fast matcher never writes rep[2] (C
/// `zstd_double_fast.c` `_cleanup`: `rep[0]`/`rep[1]` only), and the
/// single-block path (`ZSTD_compressSeqStore_singleBlock`, no splits) never
/// calls `resolveOffCodes`, so the inherited rep[2] (repStartValue[2] = 8)
/// is carried unchanged into every subsequent block. Today rustdz decode-simulates
/// rep[2] (`d_rep[2]`) and carries it forward — a latent divergence from C.
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn rep2_remains_inherited_across_blocks() {
    let n = 2 * 1024 * 1024usize;
    let data = text_data(n);
    let params =
        params_for_level_and_size(3, n as u64, None, None, 0, ParamOverrides::default()).unwrap();
    let block_size_max = max_block_size(&params, 131_072usize);

    let mut shared = DoubleFastShared::default();
    let mut savings = 0isize;
    let mut block_index = 0usize;
    let mut base = 0usize;
    while base < n {
        let rest = &data[base..];
        let block_size =
            optimal_block_size(rest, block_size_max, params.strategy, savings, 0).unwrap();
        let block_end = base + block_size;
        let (literals, sequences) =
            run_block(&data, base, block_end, &params, block_size_max, &mut shared);
        let mut body = Vec::new();
        let mut entropy2 = EntropyScratch::default();
        let mut sequences_scratch2 = SequenceScratch::default();
        let body_ctx2 = EncodeBodyCtx {
            params,
            prev_huf: None,
            prev_fse: &FseEntropy::default(),
            max_block_size: block_size_max,
            entropy: &mut entropy2,
            sequences: &mut sequences_scratch2,
        };
        let compressed = encode_compressed_body(
            &data[base..block_end],
            &literals,
            &sequences,
            &mut body,
            body_ctx2,
        )
        .is_ok();
        assert_eq!(
            shared.offset[2], 8,
            "block {block_index} (compressed={compressed}): rep[2] must stay the inherited 8, got {}",
            shared.offset[2]
        );
        let savings_delta = if compressed {
            block_size.cast_signed() - (body.len().cast_signed() + 3)
        } else {
            -3isize
        };
        savings += savings_delta;
        base = block_end;
        block_index += 1;
    }
}

/// `AttachDict` dict fill must write tagged indices (C
/// `ZSTD_writeTaggedIndex`): `hlog + 8` hash, bucket `>> 8`, low 8
/// bits the tag, index in the high bits. Every stored position must
/// round-trip through `dict_long_lookup` / `dict_small_lookup`, and
/// flipping the stored tag must make the lookup reject it.
#[test]
fn attach_dict_fill_uses_tagged_encoding_and_lookup_round_trips() {
    let prefix_len = 256usize;
    let data: Vec<u8> = (0..prefix_len + 512)
        .map(|i| u8::try_from((i * 31 + 7) & 255).unwrap())
        .collect();
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        Some(Strategy::DFast),
        prefix_len as u64,
        ParamOverrides::default(),
    )
    .unwrap();
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    let mls = params.min_match;

    let mut long_table = Vec::new();
    let mut small_table = Vec::new();
    let mut dict_long_table = Vec::new();
    let mut dict_small_table = Vec::new();
    let mut shared = DoubleFastShared::default();
    init_double_fast_state(DoubleFastInitInput {
        data: &data,
        block_start: u32::try_from(prefix_len).unwrap(),
        block_end: u32::try_from(data.len()).unwrap(),
        prefix_len: u32::try_from(prefix_len).unwrap(),
        dict_prefix: true,
        params: &params,
        long_table: &mut long_table,
        small_table: &mut small_table,
        dict_long_table: &mut dict_long_table,
        dict_small_table: &mut dict_small_table,
        dict_params: Some(&params),
        attach: true,
        input_wrap: false,
        shared: &mut shared,
    })
    .unwrap();

    assert_eq!(dict_long_table.len(), 1usize << hlog_long);
    assert_eq!(dict_small_table.len(), 1usize << hlog_small);
    assert!(dict_long_table.iter().any(|&entry| entry != 0));
    assert!(dict_small_table.iter().any(|&entry| entry != 0));

    for (bucket, &entry) in dict_long_table.iter().enumerate() {
        if entry == 0 {
            continue;
        }
        let position = entry >> 8;
        let pos = position as usize;
        assert!(pos < prefix_len);
        let full = hash_ptr(&data[pos..], hlog_long + 8, MinMatch::MinMatch8);
        assert_eq!((full >> 8) as usize, bucket);
        assert_eq!(full & 255, entry & 255);
        let u64_le = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
        assert_eq!(
            dict_long_lookup(&dict_long_table, u64_le, hlog_long),
            position
        );
    }
    for (bucket, &entry) in dict_small_table.iter().enumerate() {
        if entry == 0 {
            continue;
        }
        let position = entry >> 8;
        let pos = position as usize;
        assert!(pos < prefix_len);
        assert_eq!(position % 3, 0);
        let full = hash_ptr(&data[pos..], hlog_small + 8, mls);
        assert_eq!((full >> 8) as usize, bucket);
        assert_eq!(full & 255, entry & 255);
        let u64_le = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
        let u32_le = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        assert_eq!(
            dict_small_lookup(&dict_small_table, u64_le, u32_le, mls, hlog_small),
            position
        );
    }

    // Tag rejection: flipping the low tag bit of a stored entry must
    // make the lookup for its position return 0.
    let mut flipped_long = dict_long_table;
    let first_long = flipped_long.iter().position(|&entry| entry != 0).unwrap();
    let position = flipped_long[first_long] >> 8;
    flipped_long[first_long] ^= 1;
    let pos = position as usize;
    let u64_le = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
    assert_eq!(dict_long_lookup(&flipped_long, u64_le, hlog_long), 0);

    let mut flipped_small = dict_small_table;
    let first_small = flipped_small.iter().position(|&entry| entry != 0).unwrap();
    let position = flipped_small[first_small] >> 8;
    flipped_small[first_small] ^= 1;
    let pos = position as usize;
    let u64_le = u64::from_le_bytes(data[pos..pos + 8].try_into().unwrap());
    let u32_le = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
    assert_eq!(
        dict_small_lookup(&flipped_small, u64_le, u32_le, mls, hlog_small),
        0
    );
}

/// Runs one attach (`dictMatchState`) block with a pre-initialized shared
/// state, so the preset rep offsets are preserved (the dict tables are
/// resized but not filled — repcode checks do not need them).
fn run_block_attach(
    data: &[u8],
    base: usize,
    block_end: usize,
    params: &CParams,
    shared: &mut DoubleFastShared,
) -> (Vec<u8>, Vec<CompressSeq>) {
    let mut entropy = EntropyScratch::default();
    let mut seq_scratch = SequenceScratch::default();
    let mut long_table = Vec::new();
    let mut small_table = Vec::new();
    let mut dict_long_table = Vec::new();
    let mut dict_small_table = Vec::new();
    let mut probe_body = Vec::new();
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    double_fast_sequences(
        DoubleFastSegmentInput {
            data,
            block_start: base,
            block_end,
            prefix_len: base,
            params,
            long_table: &mut long_table,
            small_table: &mut small_table,
            shared,
            max_block_size: 131_072,
            entropy: &mut entropy,
            seq_scratch: &mut seq_scratch,
            probe_body: &mut probe_body,
            prev_huf: None,
            prev_fse: &FseEntropy::default(),
            flags: DoubleFastSegmentFlags {
                first_block: true,
                dict_prefix: true,
                attach: true,
            },
            dict_params: Some(*params),
            dict_long_table: &mut dict_long_table,
            dict_small_table: &mut dict_small_table,
            input_wrap: false,
        },
        &mut literals,
        &mut sequences,
    )
    .unwrap();
    (literals, sequences)
}

/// In attach mode C `ZSTD_index_overlap_check` rejects a repcode whose
/// target lies in the last 4 bytes of the dictionary: the 4-byte read at
/// the target would cross into the non-contiguous input buffer. The Rust
/// merged window is contiguous, so without the guard a repcode target at
/// `prefix_len - 2` (all `A`) would emit a REPCODE1 sequence instead of
/// continuing the search.
#[test]
fn attach_repcode_target_in_dict_tail_is_rejected() {
    let data = vec![b'A'; 512];
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        Some(Strategy::DFast),
        256u64,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared {
        offset: [3, 1, 8],
        offset_saved: [0, 0],
        initialized: true,
    };
    // ip = 256, offset_1 = 3 => repcode target = 256 + 1 - 3 = 254,
    // two bytes before the dictionary end.
    let (_literals, sequences) = run_block_attach(&data, 256, 512, &params, &mut shared);
    assert_ne!(
        sequences,
        Vec::<CompressSeq>::new(),
        "fixture must emit a sequence"
    );
    assert!(
        sequences[0].off_base >= 4,
        "dict-tail repcode must be rejected (C overlap check); first sequence must be a plain match, got off_base={}",
        sequences[0].off_base
    );
}

/// The immediate repcode drain in `finish_match` uses the same dict-tail
/// guard as `check_repcode`: a target in the last 4 bytes of the
/// dictionary must not emit a REPCODE1 sequence.
#[test]
fn finish_match_immediate_repcode_target_in_dict_tail_is_rejected() {
    let data = vec![b'A'; 512];
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        Some(Strategy::DFast),
        256u64,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut hash_long = vec![0u32; 1usize << params.hash_log.get()];
    let mut hash_small = vec![0u32; 1usize << params.chain_log.get()];
    let mut dict_long = vec![0u32; 1usize << params.hash_log.get()];
    let mut dict_small = vec![0u32; 1usize << params.chain_log.get()];
    let mut state = super::DoubleFastState {
        data: &data,
        hash_long: &mut hash_long,
        hash_small: &mut hash_small,
        anchor: 256,
        // offset_2 = 4: ip = 258 => target = 258 - 4 = 254 (dict tail).
        offset: [1, 4],
        offset_saved: [0, 0],
        hlog_long: params.hash_log.get(),
        hlog_small: params.chain_log.get(),
        mls: params.min_match,
        iend: 512,
        ilimit: 504,
        prefix_len: 256,
        dict_valid: true,
        attach: true,
        dict_hlog_long: params.hash_log.get(),
        dict_hlog_small: params.chain_log.get(),
        dict_long: &mut dict_long,
        dict_small: &mut dict_small,
    };
    let mut sequences = Vec::new();
    state.finish_match(&mut sequences, 256, 258).unwrap();
    assert_eq!(
        sequences,
        [],
        "dict-tail immediate repcode must be rejected"
    );
}

/// Boundary case: a repcode target exactly 4 bytes before the dictionary
/// end (`target + 4 == prefix_len`) passes the C overlap check, so the
/// repcode is accepted. Pins the guard's inclusivity.
#[test]
fn attach_repcode_target_at_dict_end_minus_four_is_accepted() {
    let data = vec![b'A'; 512];
    let params = params_for_level_and_size(
        3,
        data.len() as u64,
        Some(NonZeroU8::new(13).unwrap()),
        Some(Strategy::DFast),
        256u64,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared {
        offset: [5, 1, 8],
        offset_saved: [0, 0],
        initialized: true,
    };
    // ip = 256, offset_1 = 5 => repcode target = 256 + 1 - 5 = 252.
    let (_literals, sequences) = run_block_attach(&data, 256, 512, &params, &mut shared);
    assert_eq!(
        sequences.len(),
        1,
        "fixture must emit exactly one repcode sequence"
    );
    assert_eq!(
        sequences[0].off_base, 1,
        "target at prefix_len - 4 must emit REPCODE1"
    );
    assert_eq!(sequences[0].literals_length, 1);
}

#[test]
fn seq_count_fixture_like() {
    let n = 131_072usize;
    let buf = crate::compress::parity_fixtures::fill_deterministic(n);
    let params = params_for_level_and_size(
        3,
        n as u64,
        Some(NonZeroU8::new(17).unwrap()),
        None,
        0,
        ParamOverrides::default(),
    )
    .unwrap();
    let mut shared = DoubleFastShared::default();
    let (lit, seq) = run_block(&buf, 0, buf.len(), &params, 131_072usize, &mut shared);
    assert_eq!(params.strategy, Strategy::DFast);
    // Mirrors C `ZSTD_compressBlock_doubleFast_noDict_generic` output on
    // the identical splitmix64-derived block (see zstd_double_fast.c).
    assert_eq!(seq.len(), 31);
    assert_eq!(seq[0].literals_length, 4096);
    assert_eq!(seq[0].off_base, 4099);
    assert_eq!(seq[0].match_length, 4092);
    for s in seq.iter().skip(1) {
        assert_eq!(s.literals_length, 1);
        assert_eq!(s.off_base, 1); // REPCODE1
        assert_eq!(s.match_length, 4095);
    }
    assert_eq!(lit.len(), 4096 + 30 + 4);
}
