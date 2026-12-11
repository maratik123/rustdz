//! Golden fixture for the L1 saved-offset fallback/rotation path (task 3.4.7.1).
//!
//! The fixture is produced by the C reference implementation
//! (`zstd-rs/zstd-safe/zstd-sys/zstd`, `ZSTD_c_nbWorkers=1`); see
//! `tests/data/README.md` ("L1 saved-offset fixture").
//!
//! Input: 300 KiB deterministic data (`fill_deterministic`, block 4096,
//! splitmix64 seed 0x5EED), level 3, `window_log` 13 — small window so
//! cross-block repcodes clamp against the next block's maxRep.

use rustdz::bulk::Decompressor;
use rustdz::bulk::decompress;

const EXPECTED_SIZE: usize = 300 * 1024;
const FIXTURE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/parity/multi-block-l3-w13.zst"
));

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9u64);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn fill_deterministic(n: usize, block_size: usize) -> Vec<u8> {
    let mut state = 0x5EED_u64;
    let mut block = [0u8; 4096];
    let mut i = 0;
    while i < 4096 {
        let v = splitmix64(&mut state);
        block[i..i + 8].copy_from_slice(&v.to_le_bytes());
        i += 8;
    }
    let mut buf = Vec::with_capacity(n);
    let mut done = 0usize;
    let mut counter = 0usize;
    while done < n {
        let mut want = block_size;
        if done + want > n {
            want = n - done;
        }
        buf.extend_from_slice(&block[..want]);
        if want >= 4 {
            let base = done + want - 4;
            buf[base] = (counter & 0xff).try_into().unwrap();
            buf[base + 1] = ((counter >> 8) & 0xff).try_into().unwrap();
            buf[base + 2] = ((counter >> 16) & 0xff).try_into().unwrap();
            buf[base + 3] = ((counter >> 24) & 0xff).try_into().unwrap();
        }
        counter += 1;
        done += want;
    }
    buf
}

#[test]
fn golden_l1_frame_roundtrips() {
    let out = decompress(FIXTURE, EXPECTED_SIZE).unwrap();
    assert_eq!(out.len(), EXPECTED_SIZE);
    assert_eq!(out, fill_deterministic(EXPECTED_SIZE, 4096));
}

#[test]
fn golden_l1_frame_decodes_via_stream_upper_bound() {
    let size = Decompressor::upper_bound(FIXTURE).expect("content size missing");
    let out = decompress(FIXTURE, size).unwrap();
    assert_eq!(out, fill_deterministic(EXPECTED_SIZE, 4096));
}
