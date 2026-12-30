//! Byte-exact parity tests against the golden fixtures in `tests/data/parity/`.
//!
//! Inputs are regenerated deterministically from the same splitmix64 recipe as
//! `tests/data/scripts/generate-goldens.sh` (seed 0x5EED). The frames must match the
//! fixtures byte-for-byte.

use std::path::Path;

use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;

use super::frame::encode_frame_with_window;
use crate::cancel::NeverCancelled;
use std::num::NonZeroU8;

pub(crate) fn fill_deterministic(n: usize) -> Vec<u8> {
    fill_deterministic_with(&mut SplitMix64::seed_from_u64(0x5EED), n)
}

/// Mirrors the generator's shared-RNG behavior: each deterministic fixture
/// advances the PRNG by one 4 KiB block of 512 u64s, starting from however
/// many deterministic fixtures ran before it.
pub(crate) fn fill_deterministic_with(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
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

/// Mirrors the MT generator's `fill_text2` (tests/data/scripts/generate-mt.sh):
/// whole "line NNNNNN: ..." lines from snprintf, truncated mid-line at the tail.
pub(crate) fn fill_text2(n: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(n);
    let mut counter = 0usize;
    while buf.len() < n {
        let line = format!("line {counter:06}: the quick brown fox jumps over the lazy dog\n");
        counter += 1;
        let rem = n - buf.len();
        if line.len() > rem {
            buf.extend_from_slice(&line.as_bytes()[..rem]);
            break;
        }
        buf.extend_from_slice(line.as_bytes());
    }
    buf
}

fn fill_text(n: usize) -> Vec<u8> {
    // Mirrors the C generator (tests/data/scripts/generate-goldens.sh): full lines are
    // written with snprintf; a truncated final line writes rem-1 bytes then a
    // NUL, leaving the remainder zero-filled.
    let mut buf = vec![0u8; n];
    let mut pos = 0usize;
    let mut counter = 0usize;
    while pos < n {
        let s = format!("The quick brown fox jumps over the lazy dog {counter:06}. ");
        let rem = n - pos;
        if s.len() > rem {
            let write = rem.saturating_sub(1);
            buf[pos..pos + write].copy_from_slice(&s.as_bytes()[..write]);
            // NUL + zero padding remainder (memzeroed by the initial vec![0u8; n])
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
    window_log: u8,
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod l1_saved_offset_fixture {
    use super::*;

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn l1_saved_offset_fixture_byte_exact() {
        // Fresh PRNG (same as tests/data/scripts/generate-goldens.sh per-fixture recipe):
        // the fixture was generated with a fresh 0x5EED RNG, 300 KiB, level 3,
        // window_log 13 — see tests/data/README.md ("L1 saved-offset fixture").
        let data = fill_deterministic(300 * 1024);
        let golden = std::fs::read(fixture_path().join("multi-block-l3-w13.zst")).unwrap();
        let ours =
            encode_frame_with_window(&data, false, 3, NonZeroU8::new(13), true, NeverCancelled)
                .expect("rustdz encode failed");
        assert_eq!(
            ours.len(),
            golden.len(),
            "byte-exact mismatch: {} vs {}",
            ours.len(),
            golden.len()
        );
        assert_eq!(ours, golden);
    }
}
