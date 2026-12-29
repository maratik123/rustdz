//! Byte-exact parity tests via the public bulk API.
//!
//! Regenerates the input payload deterministically (same splitmix64 recipe as
//! `src/compress/parity_fixtures.rs`) and checks that `zstd::bulk::compress`
//! and `zstd::bulk::decompress` match the golden fixtures byte-for-byte.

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

fn fill_deterministic_with(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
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

fn fill_text(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    let mut pos = 0usize;
    let mut counter = 0usize;
    while pos < n {
        let s = format!("The quick brown fox jumps over the lazy dog {counter:06}. ");
        let rem = n - pos;
        if s.len() > rem {
            let write = rem.saturating_sub(1);
            buf[pos..pos + write].copy_from_slice(&s.as_bytes()[..write]);
            break;
        }
        buf[pos..pos + s.len()].copy_from_slice(s.as_bytes());
        pos += s.len();
        counter += 1;
    }
    buf
}

struct Fixture {
    name: &'static str,
    kind: u8, // 0 = empty, 1 = text, 2 = single block, 3 = multi-block, 4 = large
    level: i32,
    window_log: u32,
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "multi-block-l3-w14.zst",
        kind: 3,
        level: 3,
        window_log: 14,
    },
    Fixture {
        name: "multi-block-l3-w17.zst",
        kind: 3,
        level: 3,
        window_log: 17,
    },
    Fixture {
        name: "multi-block-l3-w23.zst",
        kind: 3,
        level: 3,
        window_log: 23,
    },
    Fixture {
        name: "text-l0-w17.zst",
        kind: 1,
        level: 0,
        window_log: 17,
    },
    Fixture {
        name: "text-l1-w17.zst",
        kind: 1,
        level: 1,
        window_log: 17,
    },
    Fixture {
        name: "text-l10-w17.zst",
        kind: 1,
        level: 10,
        window_log: 17,
    },
    Fixture {
        name: "text-l22-w17.zst",
        kind: 1,
        level: 22,
        window_log: 17,
    },
    Fixture {
        name: "single-block-l3-w17.zst",
        kind: 2,
        level: 3,
        window_log: 17,
    },
    Fixture {
        name: "large-l3-w23.zst",
        kind: 4,
        level: 3,
        window_log: 23,
    },
    Fixture {
        name: "empty-l3-w17.zst",
        kind: 0,
        level: 3,
        window_log: 17,
    },
];

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/parity")
}

fn data_for(kind: u8, rng: &mut SplitMix64) -> Vec<u8> {
    match kind {
        1 => fill_text(8192),
        2 => fill_deterministic_with(rng, 100 * 1024),
        3 => fill_deterministic_with(rng, 300 * 1024),
        4 => fill_deterministic_with(rng, 1024 * 1024),
        _ => Vec::new(), // 0 = empty; anything else is impossible
    }
}

fn regenerate() -> Vec<(Fixture, Vec<u8>)> {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    FIXTURES
        .iter()
        .map(|f| {
            (
                Fixture {
                    name: f.name,
                    kind: f.kind,
                    level: f.level,
                    window_log: f.window_log,
                },
                data_for(f.kind, &mut rng),
            )
        })
        .collect()
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn bulk_compress_matches_golden_fixtures() {
    let mut failures = Vec::new();
    for (f, input) in regenerate() {
        let golden = std::fs::read(fixture_path().join(f.name)).unwrap();
        // Golden fixtures were produced with an explicit windowLog; reproduce them
        // via the public override.
        let mut compressor = zstd::bulk::Compressor::new(f.level).unwrap();
        compressor
            .window_log(NonZeroU8::new(f.window_log.try_into().unwrap()))
            .unwrap();
        let bytes = compressor.compress(&input).unwrap();
        if bytes != golden {
            failures.push(format!(
                "{}: got {} golden {}",
                f.name,
                bytes.len(),
                golden.len()
            ));
        }
    }
    assert_eq!(
        failures,
        Vec::<String>::new(),
        "parity bulk compress failures:\n{}",
        failures.join("\n")
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn bulk_decompress_matches_golden_fixtures() {
    let mut failures = Vec::new();
    for (f, expected) in regenerate() {
        let golden = std::fs::read(fixture_path().join(f.name)).unwrap();
        match zstd::bulk::decompress(&golden, expected.len()) {
            Ok(bytes) if bytes == expected => {}
            Ok(bytes) => failures.push(format!(
                "{}: length mismatch (got {} expected {})",
                f.name,
                bytes.len(),
                expected.len()
            )),
            Err(e) => failures.push(format!("{}: decompress failed: {e}", f.name)),
        }
    }
    assert_eq!(
        failures,
        Vec::<String>::new(),
        "parity bulk decompress failures:\n{}",
        failures.join("\n")
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn bulk_roundtrip_fixtures_smoke() {
    for (f, input) in regenerate() {
        let golden = std::fs::read(fixture_path().join(f.name)).unwrap();
        // Round-trip through the golden frame is the load-bearing check;
        // re-encoding is not byte-exact via bulk API without windowLog override.
        let out = zstd::bulk::decompress(&golden, input.len()).unwrap();
        assert_eq!(out, input, "{}: golden round-trip mismatch", f.name);
    }
}
