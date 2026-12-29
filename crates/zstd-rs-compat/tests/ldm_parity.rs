//! Byte-exact parity tests for the LDM-enabled path (Phase 5.6.2).
//!
//! Level 17 (`BtOpt`) with windowLog 27 enables LDM (`ZSTD_resolveEnableLdm`).
//! Input is 68 MiB of repetitive 4 KiB seeded-PRNG data (same `fill_deterministic`
//! recipe as the other parity fixtures, seed 0x5EED). The frame must match
//! the golden fixture byte-for-byte.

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

const INPUT_SIZE: usize = 68 * 1024 * 1024;

fn fill_deterministic(n: usize) -> Vec<u8> {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut block = [0u8; 4096];
    for i in (0..4096).step_by(8) {
        let v = rng.next_u64();
        let r = (4096 - i).min(8);
        block[i..i + r].copy_from_slice(&v.to_le_bytes()[..r]);
    }
    let mut buf = Vec::with_capacity(n);
    let mut counter = 0u32;
    let mut done = 0;
    while done < n {
        let want = 4096usize.min(n - done);
        buf.extend_from_slice(&block[..want]);
        if want >= 4 {
            let last = buf.len() - 1;
            buf[last - 3] = (counter & 0xFF) as u8;
            buf[last - 2] = ((counter >> 8) & 0xFF) as u8;
            buf[last - 1] = ((counter >> 16) & 0xFF) as u8;
            buf[last] = ((counter >> 24) & 0xFF) as u8;
        }
        counter += 1;
        done += want;
    }
    buf
}

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/ldm/btopt-w27.zst")
}

#[cfg_attr(miri, ignore = "68 MiB LDM")]
#[test]
fn ldm_enabled_frame_byte_exact() {
    let input = fill_deterministic(INPUT_SIZE);
    let golden = std::fs::read(fixture_path()).unwrap();
    let mut compressor = zstd::bulk::Compressor::new(17).unwrap();
    compressor
        .window_log(Some(NonZeroU8::new(27).unwrap()))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "LDM-enabled frame mismatch: got {} bytes, golden {} bytes",
        bytes.len(),
        golden.len()
    );
}

#[cfg_attr(miri, ignore = "68 MiB LDM")]
#[test]
fn ldm_enabled_fixture_roundtrips() {
    let golden = std::fs::read(fixture_path()).unwrap();
    let out = zstd::bulk::decompress(&golden, INPUT_SIZE).unwrap();
    assert_eq!(out.len(), INPUT_SIZE);
    assert_eq!(out, fill_deterministic(INPUT_SIZE));
}
