//! Byte-exact parity tests against the golden fixtures in `tests/data/parity/`.
//!
//! Inputs are regenerated deterministically from the same splitmix64 recipe as
//! `scripts/generate-goldens.sh` (seed 0x5EED). The frames must match the
//! fixtures byte-for-byte.

use std::path::Path;

use super::frame::encode_frame_with_window;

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
        let want = (4096usize).min(n - done);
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
    let mut buf = Vec::new();
    let mut counter = 0usize;
    while buf.len() < n {
        let s = format!("The quick brown fox jumps over the lazy dog {counter:06}. ");
        if buf.len() + s.len() > n {
            let want = n - buf.len();
            buf.extend_from_slice(&s.as_bytes()[..want]);
            break;
        }
        buf.extend_from_slice(s.as_bytes());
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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/parity")
}

#[expect(
    clippy::inline_modules,
    reason = "test module must live inside the crate"
)]
mod tests {
    use super::*;

    fn data_for(kind: u8) -> Vec<u8> {
        match kind {
            0 => Vec::new(),
            1 => fill_text(8192),
            2 => fill_deterministic(100 * 1024),
            3 => fill_deterministic(300 * 1024),
            4 => fill_deterministic(1024 * 1024),
            _ => {
                // FIXTURES is a static table with known kinds.
                Vec::new()
            }
        }
    }

    fn fixture_len_check(name: &str, data: &[u8], level: i32, window_log: u32) {
        let golden = std::fs::read(fixture_path().join(name)).unwrap();
        let ours = encode_frame_with_window(data, false, level, window_log).unwrap();
        assert_eq!(
            ours.len(),
            golden.len(),
            "{name}: length mismatch (got {} golden {})",
            ours.len(),
            golden.len()
        );
        assert_eq!(ours, golden, "{name}: bytes differ");
    }

    #[test]
    fn fixture_parity() {
        for f in FIXTURES {
            fixture_len_check(f.name, &data_for(f.kind), f.level, f.window_log);
        }
    }
}
