//! Golden test: 2 MiB compressible-text input at level 3, produced by the C
//! reference implementation (tests/data/parity/text-l3-2mb.zst, sha256
//! 2dee036e91ec6098b91b7eba96cf8265c71b058ff7f7f991a8b0f19e79b1f58d).
//!
//! Both tests pass: byte-exact re-encode via the L3 HUF-repeat fix and the
//! multi-block treeless dispatch fix (Phase 3.4.7.4).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use zstd::bulk::{compress, decompress};

fn text_data(n: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut counter = 0usize;
    while buf.len() < n {
        buf.extend_from_slice(
            format!("line {counter:06}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
        counter += 1;
    }
    buf.truncate(n);
    buf
}

const GOLDEN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/parity/text-l3-2mb.zst"
));

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn golden_text_l3_2mb_byte_exact() {
    let input = text_data(2 * 1024 * 1024);
    let bytes = compress(&input, 3).unwrap();
    assert_eq!(bytes, GOLDEN);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn golden_text_l3_2mb_roundtrips() {
    let input = text_data(2 * 1024 * 1024);
    let out = decompress(GOLDEN, input.len()).unwrap();
    assert_eq!(out, input);
}
