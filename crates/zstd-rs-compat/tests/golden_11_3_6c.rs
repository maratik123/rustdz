//! Golden byte-exact audit for batch 11.3 (11.3.6c).
//!
//! Fixtures under `tests/data/audit/` are produced by the C reference
//! implementation (see `tests/data/scripts/generate-11.3.6c.sh`), never by
//! rustdz. Each test regenerates the exact input the C generator used and
//! asserts byte-for-byte equality of the rustdz frame. The dict+LDM case
//! was byte-exact only after the 11.3.7.1 fix (see `docs/11.3-strategies-split.md`).
//!
//! The cross-frame `CCtx` `hashSalt` advance and the `CDict` `hashSalt = 0` path
//! are *not* covered here: rustdz creates a fresh `FrameShared` per frame,
//! so a reused `Compressor`/`Encoder` still starts at `FIRST_HASH_SALT`
//! (see the 11.3.6c section of `docs/11.3-strategies-split.md`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;
use std::num::NonZeroU8;
use std::path::Path;
use zstd::bulk::{Compressor, decompress};
use zstd::parameters::{CParameter, Strategy};

const PATTERN: &[u8] = b"the quick brown fox jumps over the lazy dog\n";

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../tests/data/audit/{name}"))
}

fn fill_repeat(n: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(n);
    while buf.len() < n {
        buf.extend_from_slice(PATTERN);
    }
    buf.truncate(n);
    buf
}

fn fill_incompressible(n: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(n);
    let mut state: u32 = 1;
    for _ in 0..n {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        data.push(((state >> 16) & 0xff) as u8);
    }
    data
}

fn fill_deterministic(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    let mut block = [0u8; 4096];
    for i in (0..4096).step_by(8) {
        let v = rng.next_u64();
        let r = (4096 - i).min(8);
        block[i..i + r].copy_from_slice(&v.to_le_bytes()[..r]);
    }
    let mut buf = Vec::with_capacity(n);
    let mut counter = 0u32;
    while buf.len() < n {
        let want = 4096usize.min(n - buf.len());
        buf.extend_from_slice(&block[..want]);
        if want >= 4 {
            let last = buf.len() - 1;
            buf[last - 3] = (counter & 0xFF) as u8;
            buf[last - 2] = ((counter >> 8) & 0xFF) as u8;
            buf[last - 1] = ((counter >> 16) & 0xFF) as u8;
            buf[last] = ((counter >> 24) & 0xFF) as u8;
        }
        counter += 1;
    }
    buf
}

fn lazy_crafted_input() -> Vec<u8> {
    // Mirrors `depth_search_after_lazy_skipping_uses_lazy_skipping` in
    // `src/compress/strategy/lazy_row.rs` and the C generator's
    // `fill_lazy_crafted`.
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut frame = Vec::new();
    while frame.len() < 4000 {
        frame.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    frame.truncate(4000);
    let shared: [u8; 19] = [
        10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    ];
    frame[100] = 200;
    frame[101..120].copy_from_slice(&shared);
    frame[120] = 201;
    frame[1200] = 202;
    frame[1201..1220].copy_from_slice(&shared);
    frame[1220] = 203;
    for (idx, byte) in (30..74u8).enumerate() {
        frame[1221 + idx] = byte;
    }
    frame[1265] = 254;
    frame[3373] = 200;
    frame[3374..3393].copy_from_slice(&shared);
    frame[3393] = 203;
    for (idx, byte) in (30..74u8).enumerate() {
        frame[3394 + idx] = byte;
    }
    frame[3439] = 255;
    frame
}

fn fill_text(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    const VOCAB: &[&[u8]] = &[
        b"alpha", b"beta", b"gamma", b"delta", b"epsilon", b"zeta", b"eta", b"theta", b"iota",
        b"kappa",
    ];
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(VOCAB[(rng.next_u64() % 10) as usize]);
        out.push(b' ');
    }
    out.truncate(n);
    out
}

fn fill_structured(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut state: u32 = 1;
    while out.len() < n {
        for _ in 0..256 {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            out.push(((state >> 16) & 0xff) as u8);
        }
        out.extend_from_slice(b"abcd");
    }
    out.truncate(n);
    out
}

fn fill_deterministic_bs(rng: &mut SplitMix64, n: usize, block_size: usize) -> Vec<u8> {
    let mut block = vec![0u8; block_size];
    for i in (0..block_size).step_by(8) {
        let v = rng.next_u64();
        let r = (block_size - i).min(8);
        block[i..i + r].copy_from_slice(&v.to_le_bytes()[..r]);
    }
    let mut buf = Vec::with_capacity(n);
    let mut counter = 0u32;
    while buf.len() < n {
        let want = block_size.min(n - buf.len());
        buf.extend_from_slice(&block[..want]);
        if want >= 4 {
            let last = buf.len() - 1;
            buf[last - 3] = (counter & 0xFF) as u8;
            buf[last - 2] = ((counter >> 8) & 0xFF) as u8;
            buf[last - 1] = ((counter >> 16) & 0xFF) as u8;
            buf[last] = ((counter >> 24) & 0xFF) as u8;
        }
        counter += 1;
    }
    buf
}

fn fill_rng(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    while buf.len() < n {
        buf.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    buf.truncate(n);
    buf
}

fn encode_dfast_ldm(input: &[u8], level: i32, window_log: u8, mt: Option<u32>) -> Vec<u8> {
    let mut compressor = Compressor::new(level).unwrap();
    compressor.window_log(NonZeroU8::new(window_log)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::DFast))
        .unwrap();
    compressor
        .set_parameter(CParameter::EnableLongDistanceMatching(true))
        .unwrap();
    if let Some(m) = mt {
        compressor.multithread(Some(m));
    }
    compressor.compress(input).unwrap()
}

fn encode_simple(input: &[u8], level: i32, window_log: u8, strategy: Option<Strategy>) -> Vec<u8> {
    let mut compressor = Compressor::new(level).unwrap();
    compressor.window_log(NonZeroU8::new(window_log)).unwrap();
    if let Some(strategy) = strategy {
        compressor
            .set_parameter(CParameter::Strategy(strategy))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

fn encode_with_dict(
    input: &[u8],
    dict: &[u8],
    window_log: u8,
    strategy: Strategy,
    ldm: bool,
) -> Vec<u8> {
    let mut compressor = Compressor::with_dictionary(3, dict).unwrap();
    compressor.window_log(NonZeroU8::new(window_log)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(strategy))
        .unwrap();
    if ldm {
        compressor
            .set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

#[test]
fn lazy_skipping_lazy_and_lazy2_byte_exact() {
    for (strategy, name) in [
        (Strategy::Lazy, "lazy-skipping-lazy-w17.zst"),
        (Strategy::Lazy2, "lazy-skipping-lazy2-w17.zst"),
    ] {
        let input = lazy_crafted_input();
        let golden = std::fs::read(fixture_path(name)).unwrap();
        let bytes = encode_simple(&input, 3, 17, Some(strategy));
        assert_eq!(
            bytes,
            golden,
            "{name}: got {} golden {}",
            bytes.len(),
            golden.len()
        );
        assert_eq!(decompress(&golden, input.len()).unwrap(), input);
    }
}

#[test]
fn split_rle_non_first_block_byte_exact() {
    let mut input = fill_repeat(8192);
    input.extend_from_slice(&[b'A'; 1000]);
    let golden = std::fs::read(fixture_path("split-rle-w13.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 13, None);
    assert_eq!(
        bytes,
        golden,
        "split-rle-w13.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn split_raw_incompressible_byte_exact() {
    let mut input = fill_repeat(8192);
    input.extend_from_slice(&fill_incompressible(1000));
    let golden = std::fs::read(fixture_path("split-raw-w13.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 13, None);
    assert_eq!(
        bytes,
        golden,
        "split-raw-w13.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn double_fast_marginal_rle_byte_exact() {
    let mut input = fill_repeat(1024);
    input.extend_from_slice(&[b'A'; 1024]);
    input.extend_from_slice(&fill_repeat(1024));
    let golden = std::fs::read(fixture_path("double-fast-rle-w10.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 10, None);
    assert_eq!(
        bytes,
        golden,
        "double-fast-rle-w10.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn double_fast_marginal_raw_byte_exact() {
    let mut input = fill_repeat(1024);
    input.extend_from_slice(&fill_incompressible(1024));
    input.extend_from_slice(&fill_repeat(1024));
    let golden = std::fs::read(fixture_path("double-fast-raw-w10.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 10, None);
    assert_eq!(
        bytes,
        golden,
        "double-fast-raw-w10.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn superblock_target_cblock_size_byte_exact() {
    // TargetCBlockSize=1024 forces the superblock path (first sub-block
    // writes seq entropy, `write_entropy=true`).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let input = fill_deterministic(&mut rng, 100_000);
    let golden = std::fs::read(fixture_path("superblock-target1024-w17.zst")).unwrap();
    let mut compressor = Compressor::new(3).unwrap();
    compressor.window_log(NonZeroU8::new(17)).unwrap();
    compressor
        .set_parameter(CParameter::TargetCBlockSize(1024))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "superblock-target1024-w17.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dict_ldm_btopt_single_thread_byte_exact() {
    // 11.3.7.1: dict + BtOpt/W27 is byte-exact against the C golden,
    // with LDM forced on and forced off (both encodings match the fixture).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let dict = fill_deterministic(&mut rng, 4096);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let input = fill_deterministic(&mut rng, 300 * 1024);
    let golden = std::fs::read(fixture_path("dict-ldm-btopt-w27.zst")).unwrap();
    for ldm in [true, false] {
        let mut compressor = Compressor::with_dictionary(17, &dict).unwrap();
        compressor.window_log(NonZeroU8::new(27)).unwrap();
        compressor
            .set_parameter(CParameter::Strategy(Strategy::BtOpt))
            .unwrap();
        if ldm {
            compressor
                .set_parameter(CParameter::EnableLongDistanceMatching(true))
                .unwrap();
        }
        let bytes = compressor.compress(&input).unwrap();
        assert_eq!(
            bytes, golden,
            "dict-ldm-btopt-w27.zst (ldm={ldm}) must be byte-exact"
        );
        let mut d = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
        assert_eq!(d.decompress(&bytes, input.len()).unwrap(), input);
    }
}

#[test]
fn split_single_block_raw_byte_exact() {
    // 11.3.7.4: second block has 138 sequences and splits_len == 0, so it
    // goes through `encode_single_block`; its saving is below min_gain, so
    // it is emitted raw (kind 0, 99000 bytes).
    let mut rng = SplitMix64::seed_from_u64(1);
    let mut input = fill_text(&mut rng, 131_072);
    input.extend_from_slice(&fill_incompressible(98_000));
    let mut rng = SplitMix64::seed_from_u64(3);
    input.extend_from_slice(&fill_text(&mut rng, 1_000));
    let golden = std::fs::read(fixture_path("split-single-block-raw-w17.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 17, Some(Strategy::BtOpt));
    assert_eq!(
        bytes,
        golden,
        "split-single-block-raw-w17.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn split_partition_raw_byte_exact() {
    // 11.3.7.4: second block splits at sequence 275; the first partition is
    // compressed (368 bytes) and the final partition is raw (kind 0).
    let mut rng = SplitMix64::seed_from_u64(1);
    let mut input = fill_text(&mut rng, 131_072);
    let mut rng = SplitMix64::seed_from_u64(3);
    input.extend_from_slice(&fill_text(&mut rng, 2_000));
    input.extend_from_slice(&fill_structured(71_072));
    let golden = std::fs::read(fixture_path("split-partition-raw-w17.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 17, Some(Strategy::BtOpt));
    assert_eq!(
        bytes,
        golden,
        "split-partition-raw-w17.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn mt_dict_ldm_btopt_byte_exact() {
    // 11.3.7.4: MT dict + LDM golden (nbWorkers=1, dict 4096,
    // input 1536 KiB deterministic, L17/BtOpt/W27, LDM on).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let dict = fill_deterministic(&mut rng, 4096);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let input = fill_deterministic(&mut rng, 1536 * 1024);
    let golden = std::fs::read(fixture_path("dict-ldm-btopt-w27-mt.zst")).unwrap();
    let mut compressor = Compressor::with_dictionary(17, &dict).unwrap();
    compressor.window_log(NonZeroU8::new(27)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::BtOpt))
        .unwrap();
    compressor
        .set_parameter(CParameter::EnableLongDistanceMatching(true))
        .unwrap();
    compressor.multithread(Some(1));
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "dict-ldm-btopt-w27-mt.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    let mut d = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&bytes, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_det_alone_single_thread_byte_exact() {
    // 11.3.8.1: DFast + LDM (explicit), single-thread, det 131072 (W17, L3).
    // Before the fix, the single-thread path ignored LDM entirely (4231
    // bytes, the LDM-off frame) instead of the C LDM-on frame (4284).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let input = fill_deterministic(&mut rng, 131_072);
    let golden = std::fs::read(fixture_path("dfast-ldm-det-alone-st.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, None);
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-det-alone-st.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_det_a_det_single_thread_byte_exact() {
    // 11.3.8.1: det + 'A' + det (263168 bytes, DFast, L3/W17, LDM on).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic(&mut rng, 131_072);
    input.extend_from_slice(&[b'A'; 1024]);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic(&mut rng, 131_072));
    let golden = std::fs::read(fixture_path("dfast-ldm-detA-det-st.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, None);
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-detA-det-st.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_det_incompressible_det_single_thread_byte_exact() {
    // 11.3.8.1: det + incompressible + det (263168 bytes, DFast, L3/W17, LDM on).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic(&mut rng, 131_072);
    input.extend_from_slice(&fill_incompressible(1024));
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic(&mut rng, 131_072));
    let golden = std::fs::read(fixture_path("dfast-ldm-detInc-det-st.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, None);
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-detInc-det-st.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_big_single_thread_byte_exact() {
    // 11.3.8.1: det 300KiB + 'A' 1024 + det 300KiB (multi-block, DFast,
    // L3/W17, LDM on).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic(&mut rng, 300 * 1024);
    input.extend_from_slice(&[b'A'; 1024]);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic(&mut rng, 300 * 1024));
    let golden = std::fs::read(fixture_path("dfast-ldm-big-st.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, None);
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-big-st.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_big_multithread_byte_exact() {
    // 11.3.8.1: same input as the single-thread case, nbWorkers=1
    // (multi-job path, > 512 KiB).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic(&mut rng, 300 * 1024);
    input.extend_from_slice(&[b'A'; 1024]);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic(&mut rng, 300 * 1024));
    let golden = std::fs::read(fixture_path("dfast-ldm-big-mt1.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, Some(1));
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-big-mt1.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_marginal_single_thread_byte_exact() {
    // 11.3.8.1: marginal segments — 256-byte deterministic blocks,
    // det 300KiB + 'A' 1024 + det 300KiB (DFast, L3/W17, LDM on).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic_bs(&mut rng, 300 * 1024, 256);
    input.extend_from_slice(&[b'A'; 1024]);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic_bs(&mut rng, 300 * 1024, 256));
    let golden = std::fs::read(fixture_path("dfast-ldm-marginal-st.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, None);
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-marginal-st.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn dfast_ldm_marginal_multithread_byte_exact() {
    // 11.3.8.1: same marginal-segment input, nbWorkers=1 (multi-job path).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut input = fill_deterministic_bs(&mut rng, 300 * 1024, 256);
    input.extend_from_slice(&[b'A'; 1024]);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    input.extend_from_slice(&fill_deterministic_bs(&mut rng, 300 * 1024, 256));
    let golden = std::fs::read(fixture_path("dfast-ldm-marginal-mt1.zst")).unwrap();
    let bytes = encode_dfast_ldm(&input, 3, 17, Some(1));
    assert_eq!(
        bytes,
        golden,
        "dfast-ldm-marginal-mt1.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

// 11.3.8.2: dict (4096 deterministic bytes, same seed as the input) +
// Fast/DFast/Greedy/Lazy/Lazy2/BtLazy2, L3/W17 (W27 for the DFast pair),
// LDM off and on.
const DICT_NON_OPT_CASES: &[(usize, u8, Strategy, bool, &str)] = &[
    (8_192, 17, Strategy::DFast, false, "dict-dfast-w17-8192.zst"),
    (
        16_384,
        17,
        Strategy::DFast,
        false,
        "dict-dfast-w17-16384.zst",
    ),
    (
        32_768,
        17,
        Strategy::DFast,
        false,
        "dict-dfast-w17-32768.zst",
    ),
    (
        131_072,
        17,
        Strategy::DFast,
        false,
        "dict-dfast-w17-131072.zst",
    ),
    (
        300 * 1_024,
        17,
        Strategy::DFast,
        false,
        "dict-dfast-w17-300k.zst",
    ),
    (
        131_072,
        17,
        Strategy::DFast,
        true,
        "dict-dfast-w17-131072-ldm.zst",
    ),
    (
        131_072,
        27,
        Strategy::DFast,
        false,
        "dict-dfast-w27-131072.zst",
    ),
    (
        131_072,
        27,
        Strategy::DFast,
        true,
        "dict-dfast-w27-131072-ldm.zst",
    ),
    (
        131_072,
        17,
        Strategy::Fast,
        false,
        "dict-fast-w17-131072.zst",
    ),
    (
        131_072,
        17,
        Strategy::Fast,
        true,
        "dict-fast-w17-131072-ldm.zst",
    ),
    (
        131_072,
        17,
        Strategy::Greedy,
        false,
        "dict-greedy-w17-131072.zst",
    ),
    (
        131_072,
        17,
        Strategy::Greedy,
        true,
        "dict-greedy-w17-131072-ldm.zst",
    ),
    (
        131_072,
        17,
        Strategy::Lazy,
        false,
        "dict-lazy-w17-131072.zst",
    ),
    (
        131_072,
        17,
        Strategy::Lazy,
        true,
        "dict-lazy-w17-131072-ldm.zst",
    ),
    (
        131_072,
        17,
        Strategy::Lazy2,
        false,
        "dict-lazy2-w17-131072.zst",
    ),
    (
        131_072,
        17,
        Strategy::Lazy2,
        true,
        "dict-lazy2-w17-131072-ldm.zst",
    ),
    (
        131_072,
        17,
        Strategy::BtLazy2,
        false,
        "dict-btlazy2-w17-131072.zst",
    ),
    (
        131_072,
        17,
        Strategy::BtLazy2,
        true,
        "dict-btlazy2-w17-131072-ldm.zst",
    ),
];

#[test]
fn dict_non_opt_strategies_byte_exact() {
    // The dict-valid extDict bounds for Fast/DFast and the absolute-frame
    // column dispatch for BtLazy2 were needed for byte-exactness; LDM on
    // matches C's byCopyingCDict path (no LDM dict fill).
    for &(n, w, strategy, ldm, name) in DICT_NON_OPT_CASES {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let dict = fill_deterministic(&mut rng, 4096);
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let input = fill_deterministic(&mut rng, n);
        let golden = std::fs::read(fixture_path(name)).unwrap();
        let bytes = encode_with_dict(&input, &dict, w, strategy, ldm);
        assert_eq!(
            bytes,
            golden,
            "{name}: got {} golden {}",
            bytes.len(),
            golden.len()
        );
        let mut d = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
        assert_eq!(d.decompress(&golden, input.len()).unwrap(), input);
    }
}

#[test]
fn second_frame_on_reused_compressor_byte_exact() {
    // 11.3.7.4: second `compress()` on the same Compressor (Greedy, L5/W17,
    // two 131072-byte text frames) is byte-exact against the C golden
    // generated by reusing one ZSTD_CCtx for two `ZSTD_compress2` calls.
    let mut rng = SplitMix64::seed_from_u64(1);
    let input1 = fill_text(&mut rng, 131_072);
    let mut rng = SplitMix64::seed_from_u64(2);
    let input2 = fill_text(&mut rng, 131_072);
    let golden1 = std::fs::read(fixture_path("reuse-greedy-w17-1.zst")).unwrap();
    let golden2 = std::fs::read(fixture_path("reuse-greedy-w17-2.zst")).unwrap();
    let mut compressor = Compressor::new(5).unwrap();
    compressor.window_log(NonZeroU8::new(17)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::Greedy))
        .unwrap();
    let bytes1 = compressor.compress(&input1).unwrap();
    assert_eq!(
        bytes1,
        golden1,
        "reuse-greedy-w17-1.zst: got {} golden {}",
        bytes1.len(),
        golden1.len()
    );
    let bytes2 = compressor.compress(&input2).unwrap();
    assert_eq!(
        bytes2,
        golden2,
        "reuse-greedy-w17-2.zst: got {} golden {}",
        bytes2.len(),
        golden2.len()
    );
    assert_eq!(decompress(&golden1, input1.len()).unwrap(), input1);
    assert_eq!(decompress(&golden2, input2.len()).unwrap(), input2);
}

#[test]
fn dict_opt_6144_noldm_byte_exact() {
    // 11.3.8.4.6: dict 4096 deterministic (seed 0x5EED); input =
    // fill_rng seed 1 (1024) + dict + fill_rng seed 2 (1024) = 6144,
    // L3/W17, LDM off. All three C frames are 2070 bytes.
    for (strategy, name) in [
        (Strategy::BtOpt, "dict-btopt-w17-6144-noldm.zst"),
        (Strategy::BtUltra, "dict-btultra-w17-6144-noldm.zst"),
        (Strategy::BtUltra2, "dict-btultra2-w17-6144-noldm.zst"),
    ] {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let dict = fill_deterministic(&mut rng, 4096);
        let mut rng = SplitMix64::seed_from_u64(1);
        let mut input = fill_rng(&mut rng, 1024);
        input.extend_from_slice(&dict);
        let mut rng = SplitMix64::seed_from_u64(2);
        input.extend_from_slice(&fill_rng(&mut rng, 1024));
        let golden = std::fs::read(fixture_path(name)).unwrap();
        let bytes = encode_with_dict(&input, &dict, 17, strategy, false);
        assert_eq!(
            bytes,
            golden,
            "{name}: got {} golden {}",
            bytes.len(),
            golden.len()
        );
        let mut d = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
        assert_eq!(d.decompress(&golden, input.len()).unwrap(), input);
    }
}

#[test]
fn dict_dfast_6144_byte_exact() {
    // 13 1.3: DFast `attachDict`: dict 4096 deterministic (seed 0x5EED);
    // input = fill_rng seed 1 (1024) + dict + fill_rng seed 2 (1024) =
    // 6144 (< the DFast attach cutoff of 16 KiB), L3/W17, DFast, LDM
    // off and on.
    for (ldm, name) in [
        (false, "dict-dfast-w17-6144-noldm.zst"),
        (true, "dict-dfast-w17-6144-ldm.zst"),
    ] {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let dict = fill_deterministic(&mut rng, 4096);
        let mut rng = SplitMix64::seed_from_u64(1);
        let mut input = fill_rng(&mut rng, 1024);
        input.extend_from_slice(&dict);
        let mut rng = SplitMix64::seed_from_u64(2);
        input.extend_from_slice(&fill_rng(&mut rng, 1024));
        let golden = std::fs::read(fixture_path(name)).unwrap();
        let bytes = encode_with_dict(&input, &dict, 17, Strategy::DFast, ldm);
        assert_eq!(
            bytes,
            golden,
            "{name}: got {} golden {}",
            bytes.len(),
            golden.len()
        );
        let mut d = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
        assert_eq!(d.decompress(&golden, input.len()).unwrap(), input);
    }
}

fn double_fast_carried_history_input() -> Vec<u8> {
    // Three 1024-byte blocks (W10 caps the block size at 1024), DFast:
    // block 1 starts with all 256 byte values (so the fresh Huffman
    // table covers every symbol and validates as `Check`) plus 768
    // bytes at 1/5 'A'; block 2 (1/9 'A') has a single plain match
    // at offset 400 (bytes 100..112 repeated at 500), and its probe
    // classification flips with the carried tables (section 994,
    // compressed, with them; 1021, raw, with `None`/`default`), so
    // the carried `dRep` history must advance to 400; block 3 copies
    // 32 bytes from 400 bytes behind its first byte, so it emits a
    // repcode only when that history was advanced.
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let mut next = || {
        state = state.wrapping_mul(1_000_000_009).wrapping_add(12_345);
        state
    };
    let mut input = Vec::with_capacity(3072);
    for b in 0..=255u8 {
        input.push(b);
    }
    for i in 0..768usize {
        let s = next();
        if i.is_multiple_of(5) {
            input.push(b'A');
        } else {
            input.push(((s >> 32) & 0xff) as u8);
        }
    }
    let block2_start = input.len();
    for i in 0..1024usize {
        let s = next();
        if i.is_multiple_of(9) {
            input.push(b'A');
        } else {
            input.push(((s >> 32) & 0xff) as u8);
        }
    }
    let chunk = input[block2_start + 100..block2_start + 112].to_vec();
    input[block2_start + 500..block2_start + 512].copy_from_slice(&chunk);
    // Block 3: first byte from the LCG, then 32 bytes copied from
    // data[1649..1681] (400 bytes behind block 3's first byte).
    input.push(((next() >> 32) & 0xff) as u8);
    let rep_src = input[1649..1681].to_vec();
    input.extend_from_slice(&rep_src);
    for _ in 33..1024 {
        input.push(((next() >> 32) & 0xff) as u8);
    }
    input
}

#[test]
fn double_fast_carried_entropy_history_byte_exact() {
    let input = double_fast_carried_history_input();
    let golden = std::fs::read(fixture_path("double-fast-carried-history-w10.zst")).unwrap();
    let bytes = encode_simple(&input, 3, 10, Some(Strategy::DFast));
    assert_eq!(
        bytes,
        golden,
        "double-fast-carried-history-w10.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}
