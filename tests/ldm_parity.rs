//! Byte-exact parity tests for the LDM-enabled path (Phase 5.6.2).
//!
//! Level 17 (`BtOpt`) with windowLog 27 enables LDM (`ZSTD_resolveEnableLdm`).
//! Input is 68 MiB of repetitive 4 KiB seeded-PRNG data (same `fill_deterministic`
//! recipe as the other parity fixtures, seed 0x5EED). The frame must match
//! the golden fixture byte-for-byte.

use std::path::Path;

const INPUT_SIZE: usize = 68 * 1024 * 1024;

struct Splitmix {
    state: u64,
}

impl Splitmix {
    fn new() -> Self {
        Self { state: 0x5EED }
    }
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9u64);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EBu64);
        z ^ (z >> 31)
    }
}

fn fill_deterministic(n: usize) -> Vec<u8> {
    let mut rng = Splitmix::new();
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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/ldm/btopt-w27.zst")
}

#[test]
fn ldm_enabled_frame_byte_exact() {
    let input = fill_deterministic(INPUT_SIZE);
    let golden = std::fs::read(fixture_path()).unwrap();
    let mut compressor = rustdz::bulk::Compressor::new(17).unwrap();
    compressor.window_log(27).unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "LDM-enabled frame mismatch: got {} bytes, golden {} bytes",
        bytes.len(),
        golden.len()
    );
}

#[test]
fn ldm_enabled_fixture_roundtrips() {
    let golden = std::fs::read(fixture_path()).unwrap();
    let out = rustdz::bulk::decompress(&golden, INPUT_SIZE).unwrap();
    assert_eq!(out.len(), INPUT_SIZE);
    assert_eq!(out, fill_deterministic(INPUT_SIZE));
}
