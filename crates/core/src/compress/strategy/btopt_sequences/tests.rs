use super::*;
use super::{BtUltra2FrameInput, BtoptFrameInput};
use crate::compress::ldm::{LdmOverrides, RawSeq};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch;
use crate::compress::params::MinMatch::{MinMatch3, MinMatch4, MinMatch5, MinMatch6};
use crate::compress::params::nz;
use crate::compress::parity_fixtures::fill_deterministic;
use crate::parameters::Strategy;
use crate::test_util::{
    assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
};
use crate::workspace::MatchFinderScratch;

fn btopt_frame<'a>(
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    params: &'a CParams,
    opt_level: i32,
    shared: &'a mut BtOptShared,
    scratch: &'a mut MatchFinderScratch,
) -> Result<(), crate::error::Error> {
    btopt_sequences_frame(BtoptFrameInput {
        data,
        block_start,
        block_end,
        params,
        opt_level,
        shared,
        scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
}

fn ldm_store<'a>(
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    params: &'a CParams,
    shared: &'a mut BtOptShared,
    scratch: &'a mut MatchFinderScratch,
    enable_ldm: Option<bool>,
) -> Result<bool, crate::error::Error> {
    ldm_store_for(LdmStoreInput {
        data,
        block_start,
        block_end,
        params,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm,
        overrides: &LdmOverrides::default(),
    })
}

const fn w17_params() -> CParams {
    CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::BtOpt)
}

const SEQ_FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/btopt/btopt-seq-w17.txt"
));

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btopt_sequences_match_c_reference_fixture() {
    let params = w17_params();
    let data = fill_deterministic(131_072);

    let parsed = parse_fixture(SEQ_FIXTURE);

    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences(&data, &params, 0, &mut shared, &mut scratch).expect("btopt should succeed");
    let literals = scratch.literals_buf.as_slice();
    let sequences = scratch.seqs.as_slice();

    assert_seqs_match(sequences, &parsed.expected_seqs);
    if let Some(n) = parsed.nb_seq {
        assert_eq!(
            sequences.len(),
            n as usize,
            "sequence count must match fixture nbSeq"
        );
    }

    assert_expected_literals(literals, &parsed.litbytes, &parsed.lastlitbytes);
    assert_stored_literals(sequences, &parsed.litbytes);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btopt_sequences_with_ldm_enabled_smoke() {
    // window_log >= 27 with BtOpt enables LDM (ZSTD_resolveEnableLdm).
    let params = CParams {
        window_log: nz(27),
        ..w17_params()
    };
    let data: Vec<u8> = (0..131_072usize)
        .map(|i| u8::try_from((i / 64) % 256).unwrap())
        .collect();

    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences(&data, &params, 0, &mut shared, &mut scratch)
        .expect("btopt with LDM should succeed");
    let literals = scratch.literals_buf.as_slice();
    let sequences = scratch.seqs.as_slice();
    // literals + matches must cover the whole block
    let lit_sum: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
    let match_sum: usize = sequences.iter().map(|s| s.match_length as usize).sum();
    let consumed = lit_sum + match_sum;
    let final_literals = literals.len() - lit_sum;
    assert_eq!(consumed + final_literals, data.len());
    assert_ne!(sequences, [], "LDM-enabled btopt should emit sequences");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btultra_sequences_match_c_reference_fixture() {
    let params = CParams {
        strategy: Strategy::BtUltra,
        ..w17_params()
    };
    let data = fill_deterministic(131_072);

    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/btultra/btultra-seq-w17.txt"
    ));

    let parsed = parse_fixture(fixture);

    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences(&data, &params, 2, &mut shared, &mut scratch).expect("btultra should succeed");
    let literals = scratch.literals_buf.as_slice();
    let sequences = scratch.seqs.as_slice();

    assert_seqs_match(sequences, &parsed.expected_seqs);

    assert_expected_literals(literals, &parsed.litbytes, &parsed.lastlitbytes);
    assert_stored_literals(sequences, &parsed.litbytes);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btultra2_sequences_match_c_reference_fixture() {
    let params = CParams {
        strategy: Strategy::BtUltra2,
        ..w17_params()
    };
    let data = fill_deterministic(131_072);

    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/btultra2/btultra2-seq-w17.txt"
    ));

    let parsed = parse_fixture(fixture);

    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btultra2_sequences(&data, &params, &mut shared, &mut scratch).expect("btultra2 should succeed");
    let literals = scratch.literals_buf.as_slice();
    let sequences = scratch.seqs.as_slice();

    assert_seqs_match(sequences, &parsed.expected_seqs);

    assert_expected_literals(literals, &parsed.litbytes, &parsed.lastlitbytes);
    assert_stored_literals(sequences, &parsed.litbytes);
}

fn w27_two_block_data() -> Vec<u8> {
    // 2 blocks of 1024 bytes: repeated 64-byte period, identical intra-block structure
    (0..2048usize)
        .map(|i| u8::try_from(i % 64).unwrap())
        .collect()
}

const fn w27_btopt_params() -> CParams {
    CParams {
        window_log: nz(27),
        ..w17_params()
    }
}

const fn two_block_params(strategy: Strategy) -> CParams {
    CParams {
        strategy,
        ..w27_btopt_params()
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btopt_block1_first_sequence_has_zero_litlen() {
    let params = two_block_params(Strategy::BtOpt);
    let data = w27_two_block_data();
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_frame(&data, 0, 1024, &params, 0, &mut shared, &mut scratch)
        .expect("block 0 should succeed");
    btopt_frame(&data, 1024, 2048, &params, 0, &mut shared, &mut scratch)
        .expect("block 1 should succeed");
    let sequences = scratch.seqs.as_slice();
    assert_ne!(sequences, [], "block 1 should emit at least one sequence");
    assert_eq!(
        sequences[0].literals_length, 0,
        "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btultra_block1_first_sequence_has_zero_litlen() {
    let params = two_block_params(Strategy::BtUltra);
    let data = w27_two_block_data();
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: 0,
        block_end: 1024,
        params: &params,
        opt_level: 2,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block 0 should succeed");
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: 1024,
        block_end: 2048,
        params: &params,
        opt_level: 2,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block 1 should succeed");
    let sequences = scratch.seqs.as_slice();
    assert_ne!(sequences, [], "block 1 should emit at least one sequence");
    assert_eq!(
        sequences[0].literals_length, 0,
        "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btultra2_block1_first_sequence_has_zero_litlen() {
    let params = two_block_params(Strategy::BtUltra2);
    let data = w27_two_block_data();
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btultra2_sequences_frame(BtUltra2FrameInput {
        data: &data,
        block_start: 0,
        block_end: 1024,
        params: &params,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block 0 should succeed");
    btultra2_sequences_frame(BtUltra2FrameInput {
        data: &data,
        block_start: 1024,
        block_end: 2048,
        params: &params,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block 1 should succeed");
    let sequences = scratch.seqs.as_slice();
    assert_ne!(sequences, [], "block 1 should emit at least one sequence");
    assert_eq!(
        sequences[0].literals_length, 0,
        "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
    );
}
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btopt_first_content_block_with_dict_skips_first_position() {
    // C `ZSTD_compressBlock_opt_generic` does `ip += (ip == prefixStart)`:
    // the first content position (block_start == prefix_len, here 512) is
    // skipped, so the first sequence has litlen == 1, not a match at the
    // first content position against the dictionary.
    let params = w27_btopt_params();
    let block = fill_deterministic(512);
    let mut frame = Vec::new();
    frame.extend_from_slice(&block);
    frame.extend_from_slice(&block);
    let dict_len = 512usize;
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    shared
        .seed_prefix(&frame, dict_len, &params, true, true)
        .expect("seed_prefix");
    btopt_sequences_frame(BtoptFrameInput {
        data: &frame,
        block_start: dict_len,
        block_end: frame.len(),
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("first content block should succeed");
    let sequences = scratch.seqs.as_slice();
    assert_ne!(
        sequences,
        [],
        "first content block should emit at least one sequence"
    );
    assert_eq!(
        sequences[0].literals_length, 1,
        "first content block must skip the first position (ip == prefixStart)"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btopt_two_blocks_with_dict_first_sequences() {
    // CDict-derived parameters (w19/c14/h14/s6/m3/target128, window log
    // from the main selection): block 0 starts at the dict boundary and
    // block 1 must find the HC3 match at raw offset 8192, which only
    // happens with the C `ZSTD_buildSeqStore` 384/192 `nextToUpdate`
    // clamp at block start.
    let params = CParams::new(19, 14, 14, 6, MinMatch3, 128, Strategy::BtOpt);
    let dict_part = fill_deterministic(4096);
    let input_part = fill_deterministic(262_144);
    let mut frame = Vec::new();
    frame.extend_from_slice(&dict_part);
    frame.extend_from_slice(&input_part);
    let dict_len = 4096usize;
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    shared
        .seed_prefix(&frame, dict_len, &params, true, true)
        .expect("seed");
    btopt_sequences_frame(BtoptFrameInput {
        data: &frame,
        block_start: dict_len,
        block_end: dict_len + 131_072,
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block0");
    let first0 = scratch.seqs.first().expect("block0 should emit a sequence");
    assert_eq!(first0.literals_length, 1);
    assert_eq!(first0.off_base, 4099); // raw offset 4096 + REP_START_LEN
    assert_eq!(first0.match_length, 8187);
    btopt_sequences_frame(BtoptFrameInput {
        data: &frame,
        block_start: dict_len + 131_072,
        block_end: dict_len + 262_144,
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block1");
    let first1 = scratch.seqs.first().expect("block1 should emit a sequence");
    assert_eq!(first1.literals_length, 0);
    assert_eq!(first1.off_base, 8195); // raw offset 8192 + REP_START_LEN
    assert_eq!(first1.match_length, 4092);
}

/// Block 256 of the LDM frame (seed 0x5EED, windowLog 27, level 17).
/// The rustdz port targets the single-threaded path (per-block LDM,
/// mirror of `ZSTD_buildSeqStore`), whose ground truth (C reference,
/// nbWorkers=0) for block 256 is 32 sequences / 32 stored literals /
/// 4 trailing literal bytes. The multithreaded golden fixture (nbWorkers=1)
/// uses job-level LDM and yields 32 sequences / 30 stored literals /
/// 4 trailing literal bytes; that divergence is reported by the
/// byte-exact `ldm_parity` test.
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_block256_final_stretch_matches_golden_split() {
    let data = fill_deterministic(68 * 1024 * 1024);
    let params = CParams::new(27, 15, 16, 2, MinMatch5, 0, Strategy::BtOpt);
    let block_size = 131_072usize;
    let start = 256 * block_size;
    let end = (start + block_size).min(data.len());
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    // replay blocks 0..255 (frame-persistent state), then run block 256
    for b in 0..256 {
        let s = b * block_size;
        let e = (s + block_size).min(data.len());
        btopt_frame(&data, s, e, &params, 0, &mut shared, &mut scratch).expect("replay block");
    }
    btopt_frame(&data, start, end, &params, 0, &mut shared, &mut scratch).expect("block 256");
    let sequences = scratch.seqs.as_slice();
    let stored: u32 = sequences.iter().map(|s| s.literals_length).sum();
    let trailing = scratch.literals_buf.len() - stored as usize;
    assert_eq!(sequences.len(), 32, "32 sequences");
    assert_eq!(
        stored, 32,
        "stored literals must be 32 (single-threaded C), got {stored}"
    );
    assert_eq!(
        trailing, 4,
        "4 trailing literal bytes (single-threaded C), got {trailing}"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_override_controls_store() {
    // Default off (BtOpt, window 20): explicit true enables LDM.
    let params = CParams {
        window_log: nz(20),
        ..w17_params()
    };
    let data: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from(i / 37).unwrap())
        .collect();
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    let store = ldm_store(
        &data,
        0,
        data.len(),
        &params,
        &mut shared,
        &mut scratch,
        Some(true),
    )
    .expect("ldm_store_for");
    assert!(store, "explicit enable must build an LDM store");
    let store = ldm_store(
        &data,
        0,
        data.len(),
        &params,
        &mut shared,
        &mut scratch,
        Some(false),
    )
    .expect("ldm_store_for");
    assert!(!store, "explicit disable must skip the LDM store");

    // Default on (BtUltra2, window 31): explicit false disables LDM.
    let params_on = CParams {
        strategy: Strategy::BtUltra2,
        window_log: nz(31),
        ..w17_params()
    };
    let mut shared = BtOptShared::new(&params_on, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    let store = ldm_store(
        &data,
        0,
        data.len(),
        &params_on,
        &mut shared,
        &mut scratch,
        Some(false),
    )
    .expect("ldm_store_for");
    assert!(!store, "explicit disable must skip a default-enabled LDM");
    let store = ldm_store(
        &data,
        0,
        data.len(),
        &params_on,
        &mut shared,
        &mut scratch,
        None,
    )
    .expect("ldm_store_for");
    assert!(store, "internal default must build an LDM store");
}

#[test]
fn btopt_ldm_store_uses_dictionary_entries() {
    // Production entry: seed_prefix loads the dictionary prefix (frame[0..512])
    // and ldm_store_for generates sequences for the first content block
    // (frame[512..1024]). The frame is one deterministic 512-byte block repeated
    // twice, so the only 64-byte windows that repeat are the dict/content
    // counterparts, at offset 512. Without dict entries in the LDM hash
    // table, no sequence is expected.
    let params = w27_btopt_params();
    let block = fill_deterministic(512);
    let mut frame = Vec::new();
    frame.extend_from_slice(&block);
    frame.extend_from_slice(&block);
    let dict_len = 512usize;
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    shared
        .seed_prefix(&frame, dict_len, &params, true, true)
        .expect("seed_prefix");
    let enabled = ldm_store(
        &frame,
        dict_len,
        frame.len(),
        &params,
        &mut shared,
        &mut scratch,
        None,
    )
    .expect("ldm_store_for");
    assert!(enabled, "BtOpt window 27 must enable LDM");
    assert_ne!(
        scratch.raw_seq_store.seq,
        Vec::<RawSeq>::new(),
        "expected LDM sequences matching into the dictionary prefix"
    );
    assert!(
        scratch
            .raw_seq_store
            .seq
            .iter()
            .any(|seq| seq.offset as usize == dict_len),
        "expected a sequence at offset 512 (dict/content counterpart)"
    );
}

fn probe_a_history(n: usize) -> Vec<u8> {
    let xs: Vec<u8> = (1u16..=255)
        .filter(|b| *b != 0x41)
        .map(|b| u8::try_from(b).expect("byte"))
        .collect();
    let mut hist = Vec::new();
    for i in 0..n {
        hist.push(xs[i % xs.len()]);
        hist.extend(std::iter::repeat_n(b'A', 32));
    }
    hist
}

fn probe_order_for_cycle(lo: usize, hi: usize, cycle: usize) -> Vec<usize> {
    let count = hi - lo + 1;
    let step = if count % 2 == 0 { 23 } else { 5 };
    (0..count)
        .map(|idx| lo + ((idx * step + cycle * 11) % count))
        .collect()
}

fn probe_hist_runs(cycles: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for cycle in 0..cycles {
        for l in probe_order_for_cycle(3, 64, cycle) {
            out.push(b'Q');
            out.extend(std::iter::repeat_n(b'A', l));
            out.push(b'Z');
        }
    }
    out
}

fn probe_strict_spans(
    block_start: usize,
    run_start: usize,
    run_end: usize,
    seqs: &[crate::compress::sequences::CompressSeq],
) -> Vec<(usize, usize, u32, u32, u32)> {
    let mut pos = block_start;
    let mut spans = Vec::new();
    for s in seqs {
        let start = pos;
        let end = pos + s.literals_length as usize + s.match_length as usize;
        if start >= run_start && start < run_end {
            spans.push((start, end, s.literals_length, s.off_base, s.match_length));
        }
        pos = end;
    }
    spans
}

#[test]
fn btopt_skewed_xa32_history_splits_pure_run_65_into_two_sequences() {
    let params = CParams::new(17, 15, 16, 2, MinMatch3, 4095, Strategy::BtOpt);
    let hist = probe_a_history(200);
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences_frame(BtoptFrameInput {
        data: &hist,
        block_start: 0,
        block_end: hist.len(),
        params: &params,
        opt_level: 2,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("history");
    let mut frame = hist.clone();
    frame.extend(std::iter::repeat_n(b'A', 65));
    for i in 0..16 {
        frame.push(u8::try_from(((i * 31 + 7) % 254) + 1).expect("byte"));
    }
    btopt_sequences_frame(BtoptFrameInput {
        data: &frame,
        block_start: hist.len(),
        block_end: frame.len(),
        params: &params,
        opt_level: 2,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("run block");
    let seqs = &scratch.seqs;
    // Pinning (A.2/A.2d): strict run_seqs == 2, exactly
    // (lit, off, ml) = (0, 1, 31) then (2, 1, 31); 1 trailing literal.
    assert_eq!(
        seqs.iter()
            .map(|s| (s.literals_length, s.off_base, s.match_length))
            .collect::<Vec<_>>(),
        [(0, 1, 31), (2, 1, 31)]
    );
    assert_eq!(
        probe_strict_spans(hist.len(), hist.len(), hist.len() + 65, seqs),
        [
            (hist.len(), hist.len() + 31, 0, 1, 31),
            (hist.len() + 31, hist.len() + 64, 2, 1, 31),
        ]
    );
}

#[test]
fn btopt_runs_r4_history_splits_pure_run_128_into_five_sequences() {
    // Pinning (A.2d/A.2e max): two-block, history block then a pure
    // run of 128 'A'; strict run_seqs == 5 with the spans below
    // (relative starts 0, 11, 37, 65, 98; all lit 0, off 1).
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 8, Strategy::BtOpt);
    let hist = probe_hist_runs(4);
    let mut data = hist.clone();
    data.extend(std::iter::repeat_n(b'A', 128));
    let mut shared = BtOptShared::new(&params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: 0,
        block_end: hist.len(),
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("history block");
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: hist.len(),
        block_end: data.len(),
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: Some(false),
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("run block");
    let seqs = &scratch.seqs;
    assert_eq!(
        seqs.iter()
            .map(|s| (s.literals_length, s.off_base, s.match_length))
            .collect::<Vec<_>>(),
        [(0, 1, 11), (0, 1, 26), (0, 1, 28), (0, 1, 33), (0, 1, 30)]
    );
    let r = hist.len();
    assert_eq!(
        probe_strict_spans(r, r, r + 128, seqs),
        [
            (r, r + 11, 0, 1, 11),
            (r + 11, r + 37, 0, 1, 26),
            (r + 37, r + 65, 0, 1, 28),
            (r + 65, r + 98, 0, 1, 33),
            (r + 98, r + 128, 0, 1, 30),
        ]
    );
}

fn sweep_params(window_log: u8, min_match: MinMatch, target_length: u32) -> CParams {
    match window_log {
        17 => CParams::new(17, 15, 16, 2, min_match, target_length, Strategy::BtOpt),
        19 => CParams::new(19, 14, 14, 6, min_match, target_length, Strategy::BtOpt),
        27 => CParams::new(27, 15, 16, 2, min_match, target_length, Strategy::BtOpt),
        _ => unreachable!("sweep only uses window logs 17, 19 and 27"),
    }
}

fn sweep_filler(n: usize, seed: usize) -> Vec<u8> {
    (0..n)
        .map(|i| {
            let mut v = u8::try_from(((i * 37 + seed * 13 + 11) % 254) + 1)
                .expect("filler byte fits in u8");
            if v == b'A' {
                v = b'B';
            }
            v
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepHistory {
    RunsR4,
    RunsR1,
    MlCycle,
    Skewed,
    DictAllA,
    DictNonA,
}

fn sweep_history_bytes(kind: SweepHistory) -> Vec<u8> {
    match kind {
        SweepHistory::RunsR4 => probe_hist_runs(4),
        SweepHistory::RunsR1 => probe_hist_runs(1),
        SweepHistory::MlCycle => {
            let mut out = Vec::new();
            for cycle in 0..3 {
                for l in probe_order_for_cycle(3, 32, cycle) {
                    out.push(b'M');
                    out.extend(std::iter::repeat_n(b'A', l));
                    out.push(b'Z');
                }
            }
            out
        }
        SweepHistory::Skewed => probe_a_history(200),
        SweepHistory::DictAllA => std::iter::repeat_n(b'A', 512).collect(),
        SweepHistory::DictNonA => sweep_filler(512, 7),
    }
}

fn sweep_run_seqs_history(
    params: &CParams,
    opt_level: i32,
    history: &[u8],
    run_len: usize,
    prefix_len: usize,
    suffix_len: usize,
    enable_ldm: Option<bool>,
) -> usize {
    let mut data = history.to_vec();
    data.extend(sweep_filler(prefix_len, 2));
    let run_start = data.len();
    data.extend(std::iter::repeat_n(b'A', run_len));
    data.extend(sweep_filler(suffix_len, 3));
    let mut shared = BtOptShared::new(params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: 0,
        block_end: history.len(),
        params,
        opt_level,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("sweep history block");
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: history.len(),
        block_end: data.len(),
        params,
        opt_level,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("sweep run block");
    probe_strict_spans(history.len(), run_start, run_start + run_len, &scratch.seqs).len()
}

fn sweep_run_seqs_dict(
    params: &CParams,
    opt_level: i32,
    dict: &[u8],
    run_len: usize,
    prefix_len: usize,
    suffix_len: usize,
    enable_ldm: Option<bool>,
) -> usize {
    let mut frame = dict.to_vec();
    frame.extend(sweep_filler(prefix_len, 2));
    let run_start = frame.len();
    frame.extend(std::iter::repeat_n(b'A', run_len));
    frame.extend(sweep_filler(suffix_len, 3));
    let dict_len = dict.len();
    let mut shared = BtOptShared::new(params, &LdmOverrides::default(), false, None);
    let mut scratch = MatchFinderScratch::default();
    shared
        .seed_prefix(&frame, dict_len, params, true, true)
        .expect("sweep seed_prefix");
    btopt_sequences_frame(BtoptFrameInput {
        data: &frame,
        block_start: dict_len,
        block_end: frame.len(),
        params,
        opt_level,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("sweep dict content block");
    probe_strict_spans(dict_len, run_start, run_start + run_len, &scratch.seqs).len()
}

#[derive(Clone, Copy)]
struct SweepConfig {
    opt_level: i32,
    window_log: u8,
    min_match: MinMatch,
    target_length: u32,
    ldm_default: bool,
    prefix_len: usize,
    suffix_len: usize,
}

fn sweep_config(
    opt_level: i32,
    window_log: u8,
    min_match: MinMatch,
    target_length: u32,
    ldm_default: bool,
    prefix_len: usize,
    suffix_len: usize,
) -> SweepConfig {
    SweepConfig {
        opt_level,
        window_log,
        min_match,
        target_length,
        ldm_default,
        prefix_len,
        suffix_len,
    }
}

struct SweepStageARangeInput<'a> {
    kind: SweepHistory,
    opt_level: i32,
    min_match: MinMatch,
    target_length: u32,
    prefix_len: usize,
    suffix_len: usize,
    lo: usize,
    hi: usize,
    cases: &'a mut usize,
    max_seen: &'a mut usize,
}

fn sweep_stage_a_range(input: SweepStageARangeInput<'_>) {
    let SweepStageARangeInput {
        kind,
        opt_level,
        min_match,
        target_length,
        prefix_len,
        suffix_len,
        lo,
        hi,
        cases,
        max_seen,
    } = input;
    // Full run lengths for a dangerous config, reusing the exact
    // pinning history definitions and block shapes. Reduced for the 60 s
    // debug gate: runs_r1 full sweep dropped (sampled in Stage B) and
    // the skewed sweep capped at 2048 (4095 is sampled in Stage B).
    let params = sweep_params(17, min_match, target_length);
    let history = sweep_history_bytes(kind);
    for run_len in lo..=hi {
        let run_seqs = sweep_run_seqs_history(
            &params,
            opt_level,
            &history,
            run_len,
            prefix_len,
            suffix_len,
            Some(false),
        );
        *cases += 1;
        if run_seqs > *max_seen {
            *max_seen = run_seqs;
            eprintln!(
                "Stage A new max {max_seen}: {kind:?} opt {opt_level} min_match {min_match:?} target {target_length} run_len {run_len}"
            );
        }
        assert!(
            run_seqs < 150,
            "Stage A {kind:?} opt {opt_level} min_match {min_match:?} target {target_length} run_len {run_len}: run_seqs {run_seqs} >= 150"
        );
    }
}

fn sweep_configs() -> Vec<SweepConfig> {
    // Coordinate variations from a base config plus six interaction
    // configs. LDM default (None) is only meaningful at window 27,
    // where it differs from off; window 17/19 default is off.
    let mut v = vec![sweep_config(0, 17, MinMatch5, 8, false, 0, 16)];
    for opt in [1, 2, 3] {
        v.push(sweep_config(opt, 17, MinMatch5, 8, false, 0, 16));
    }
    for target in [0u32, 1, 2, 4, 16, 32, 128, 512, 4095] {
        v.push(sweep_config(0, 17, MinMatch5, target, false, 0, 16));
    }
    for mm in [MinMatch3, MinMatch4, MinMatch6] {
        v.push(sweep_config(0, 17, mm, 8, false, 0, 16));
    }
    for window in [19u8, 27] {
        v.push(sweep_config(0, window, MinMatch5, 8, false, 0, 16));
    }
    v.push(sweep_config(0, 27, MinMatch5, 8, true, 0, 16));
    v.push(sweep_config(0, 17, MinMatch5, 8, false, 16, 16));
    v.push(sweep_config(0, 17, MinMatch5, 8, false, 512, 0));
    v.push(sweep_config(2, 17, MinMatch3, 4095, false, 0, 16));
    v.push(sweep_config(0, 17, MinMatch5, 0, false, 0, 16));
    v.push(sweep_config(3, 19, MinMatch6, 1, false, 16, 16));
    v.push(sweep_config(1, 27, MinMatch4, 16, true, 16, 16));
    v.push(sweep_config(2, 27, MinMatch3, 512, false, 512, 0));
    v.push(sweep_config(3, 19, MinMatch4, 32, false, 512, 0));
    v
}

fn sweep_stage_b_history(kind: SweepHistory, cases: &mut usize, max_seen: &mut usize) {
    // Sampled run lengths for one history (including dict prefixes).
    // Placements: first (prefix 0 + suffix 16), interior (prefix 16 +
    // suffix 16), trailing (prefix 512, run at block end).
    // Reduced from 16 sampled lengths to 8 for the 60 s debug gate.
    let run_lengths = [1usize, 2, 5, 16, 128, 512, 2048, 4095];
    let bytes = sweep_history_bytes(kind);
    for cfg in &sweep_configs() {
        let params = sweep_params(cfg.window_log, cfg.min_match, cfg.target_length);
        let enable_ldm = if cfg.ldm_default { None } else { Some(false) };
        for run_len in run_lengths {
            let run_seqs = match kind {
                SweepHistory::DictAllA | SweepHistory::DictNonA => sweep_run_seqs_dict(
                    &params,
                    cfg.opt_level,
                    &bytes,
                    run_len,
                    cfg.prefix_len,
                    cfg.suffix_len,
                    enable_ldm,
                ),
                _ => sweep_run_seqs_history(
                    &params,
                    cfg.opt_level,
                    &bytes,
                    run_len,
                    cfg.prefix_len,
                    cfg.suffix_len,
                    enable_ldm,
                ),
            };
            *cases += 1;
            if run_seqs > *max_seen {
                *max_seen = run_seqs;
                eprintln!(
                    "Stage B new max {max_seen}: {0:?} opt {1} window {2} min_match {3:?} target {4} ldm_default {5} prefix {6} suffix {7} run_len {8}",
                    kind,
                    cfg.opt_level,
                    cfg.window_log,
                    cfg.min_match,
                    cfg.target_length,
                    cfg.ldm_default,
                    cfg.prefix_len,
                    cfg.suffix_len,
                    run_len
                );
            }
            assert!(
                run_seqs < 150,
                "Stage B {0:?} opt {1} window {2} min_match {3:?} target {4} ldm_default {5} prefix {6} suffix {7} run_len {8}: run_seqs {9} >= 150",
                kind,
                cfg.opt_level,
                cfg.window_log,
                cfg.min_match,
                cfg.target_length,
                cfg.ldm_default,
                cfg.prefix_len,
                cfg.suffix_len,
                run_len,
                run_seqs
            );
        }
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_1_256() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 1,
        hi: 256,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_257_512() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 257,
        hi: 512,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_513_1024() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 513,
        hi: 1024,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_1025_1280() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 1025,
        hi: 1280,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_1281_1536() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 1281,
        hi: 1536,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_1537_1792() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 1537,
        hi: 1792,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_1793_2048() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 1793,
        hi: 2048,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_2049_2304() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 2049,
        hi: 2304,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_2305_2560() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 2305,
        hi: 2560,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_2561_2816() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 2561,
        hi: 2816,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_2817_3072() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 2817,
        hi: 3072,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_3073_3328() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 3073,
        hi: 3328,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_3329_3584() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 3329,
        hi: 3584,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_3585_3840() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 3585,
        hi: 3840,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_runs_r4_3841_4095() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::RunsR4,
        opt_level: 0,
        min_match: MinMatch5,
        target_length: 8,
        prefix_len: 0,
        suffix_len: 0,
        lo: 3841,
        hi: 4095,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1_64() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1,
        hi: 64,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_65_128() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 65,
        hi: 128,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_129_192() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 129,
        hi: 192,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_193_256() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 193,
        hi: 256,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_257_320() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 257,
        hi: 320,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_321_384() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 321,
        hi: 384,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_385_448() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 385,
        hi: 448,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_449_512() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 449,
        hi: 512,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_513_576() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 513,
        hi: 576,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_577_640() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 577,
        hi: 640,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_641_704() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 641,
        hi: 704,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_705_768() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 705,
        hi: 768,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_769_832() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 769,
        hi: 832,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_833_896() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 833,
        hi: 896,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_897_960() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 897,
        hi: 960,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_961_1024() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 961,
        hi: 1024,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1025_1088() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1025,
        hi: 1088,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1089_1152() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1089,
        hi: 1152,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1153_1216() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1153,
        hi: 1216,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1217_1280() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1217,
        hi: 1280,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1281_1344() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1281,
        hi: 1344,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1345_1408() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1345,
        hi: 1408,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1409_1472() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1409,
        hi: 1472,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1473_1536() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1473,
        hi: 1536,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1537_1600() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1537,
        hi: 1600,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1601_1664() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1601,
        hi: 1664,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1665_1728() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1665,
        hi: 1728,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1729_1792() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1729,
        hi: 1792,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1793_1856() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1793,
        hi: 1856,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1857_1920() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1857,
        hi: 1920,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1921_1984() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1921,
        hi: 1984,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_a_skewed_1985_2048() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_a_range(SweepStageARangeInput {
        kind: SweepHistory::Skewed,
        opt_level: 2,
        min_match: MinMatch3,
        target_length: 4095,
        prefix_len: 0,
        suffix_len: 16,
        lo: 1985,
        hi: 2048,
        cases: &mut cases,
        max_seen: &mut max_seen,
    });
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_runs_r4() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::RunsR4, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_runs_r1() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::RunsR1, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_ml_cycle() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::MlCycle, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_skewed() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::Skewed, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_dict_all_a() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::DictAllA, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn partition_rle_bounded_sweep_stage_b_dict_non_a() {
    // Bounded, deterministic (seeded histories, no rand) empirical sweep:
    // strict counting (sequence start in [run_start, run_end)). Every case
    // asserts run_seqs < 150; only max_seen is tracked, never asserted as
    // <= 5, so a 6..149 finding keeps the test green and is recorded in docs.
    let mut cases = 0usize;
    let mut max_seen = 0usize;
    sweep_stage_b_history(SweepHistory::DictNonA, &mut cases, &mut max_seen);
    eprintln!("partition_rle_bounded_sweep: cases={cases} max_seen={max_seen}");
    assert!(max_seen < 150, "max_seen {max_seen} >= 150");
}
