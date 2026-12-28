use super::*;
use super::{BtUltra2FrameInput, BtoptFrameInput};
use crate::compress::ldm::{LdmOverrides, RawSeq};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch::{MinMatch3, MinMatch5};
use crate::compress::params::nz;
use crate::compress::parity_fixtures::fill_deterministic;
use crate::parameters::Strategy;
use crate::test_util::{
    assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
};
use crate::workspace::MatchFinderScratch;

const fn w17_params() -> CParams {
    CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::BtOpt)
}

const SEQ_FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/btopt/btopt-seq-w17.txt"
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
        "/tests/data/btultra/btultra-seq-w17.txt"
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
        "/tests/data/btultra2/btultra2-seq-w17.txt"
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
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: 0,
        block_end: 1024,
        params: &params,
        opt_level: 0,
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
        opt_level: 0,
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
        btopt_sequences_frame(BtoptFrameInput {
            data: &data,
            block_start: s,
            block_end: e,
            params: &params,
            opt_level: 0,
            shared: &mut shared,
            scratch: &mut scratch,
            enable_ldm: None,
            external_seqs: None,
            ldm_overrides: LdmOverrides::default(),
        })
        .expect("replay block");
    }
    btopt_sequences_frame(BtoptFrameInput {
        data: &data,
        block_start: start,
        block_end: end,
        params: &params,
        opt_level: 0,
        shared: &mut shared,
        scratch: &mut scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
    .expect("block 256");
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
    let store = ldm_store_for(LdmStoreInput {
        data: &data,
        block_start: 0,
        block_end: data.len(),
        params: &params,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm: Some(true),
        overrides: &LdmOverrides::default(),
    })
    .expect("ldm_store_for");
    assert!(store, "explicit enable must build an LDM store");
    let store = ldm_store_for(LdmStoreInput {
        data: &data,
        block_start: 0,
        block_end: data.len(),
        params: &params,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm: Some(false),
        overrides: &LdmOverrides::default(),
    })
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
    let store = ldm_store_for(LdmStoreInput {
        data: &data,
        block_start: 0,
        block_end: data.len(),
        params: &params_on,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm: Some(false),
        overrides: &LdmOverrides::default(),
    })
    .expect("ldm_store_for");
    assert!(!store, "explicit disable must skip a default-enabled LDM");
    let store = ldm_store_for(LdmStoreInput {
        data: &data,
        block_start: 0,
        block_end: data.len(),
        params: &params_on,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm: None,
        overrides: &LdmOverrides::default(),
    })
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
    let enabled = ldm_store_for(LdmStoreInput {
        data: &frame,
        block_start: dict_len,
        block_end: frame.len(),
        params: &params,
        ldm_state: &mut shared.ldm_state,
        store: &mut scratch.raw_seq_store,
        enable_ldm: None,
        overrides: &LdmOverrides::default(),
    })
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
