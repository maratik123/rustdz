//! Golden byte-exact audit for batch 11.3 (11.3.6c).
//!
//! Fixtures under `tests/data/audit/` are produced by the C reference
//! implementation (see `tests/data/scripts/generate-11.3.6c.sh`), never by
//! rustdz. Each test regenerates the exact input the C generator used and
//! asserts byte-for-byte equality of the rustdz frame, except the
//! dict+LDM case, which is round-trip only: rustdz does not byte-match the
//! C golden there (a bug revealed by the audit, see `docs/11.3-strategies-split.md`).
//!
//! The cross-frame `CCtx` `hashSalt` advance and the `CDict` `hashSalt = 0` path
//! are *not* covered here: rustdz creates a fresh `FrameShared` per frame,
//! so a reused `Compressor`/`Encoder` still starts at `FIRST_HASH_SALT`
//! (see the 11.3.6c section of `docs/11.3-strategies-split.md`).

use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;
use rustdz::bulk::{Compressor, decompress};
use rustdz::parameters::{CParameter, Strategy};
use std::num::NonZeroU8;
use std::path::Path;

const PATTERN: &[u8] = b"the quick brown fox jumps over the lazy dog\n";

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/audit/{name}"))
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
fn dict_ldm_btopt_single_thread_roundtrip_only() {
    // Byte-exact audit: rustdz does NOT byte-match the C golden for this
    // dict+BtOpt input (both frames are 246 bytes, first differing byte at
    // offset 9, the first block header). The same mismatch occurs with LDM
    // forced on, forced off and auto, while the no-dict BtOpt/W27 frame is
    // byte-exact -- so the divergence is dict+BtOpt, not LDM. This is a
    // bug revealed by the 11.3.6c audit, recorded in docs/11.3-strategies-split.md
    // (11.3.7); it is not fixed here. Round-trip only, like the L2 fixture.
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let dict = fill_deterministic(&mut rng, 4096);
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let input = fill_deterministic(&mut rng, 300 * 1024);
    let golden = std::fs::read(fixture_path("dict-ldm-btopt-w27.zst")).unwrap();
    let mut compressor = Compressor::with_dictionary(17, &dict).unwrap();
    compressor.window_log(NonZeroU8::new(27)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::BtOpt))
        .unwrap();
    compressor
        .set_parameter(CParameter::EnableLongDistanceMatching(true))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_ne!(
        bytes, golden,
        "dict-ldm-btopt-w27.zst must still be byte-different (audit)"
    );
    assert_eq!(bytes.len(), golden.len());
    // Round-trip of both frames through a dictionary-aware decompressor.
    let mut d = rustdz::bulk::Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&bytes, input.len()).unwrap(), input);
    let mut d2 = rustdz::bulk::Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d2.decompress(&golden, input.len()).unwrap(), input);
}
