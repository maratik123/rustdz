//! Golden L2 test: 2 MiB compressible-text input at level 3 (`DFast`), produced
//! by the C reference implementation (tests/data/parity/text-l3-2mb.zst, sha256
//! 2dee036e91ec6098b91b7eba96cf8265c71b058ff7f7f991a8b0f19e79b1f58d).
//!
//! This scenario exercises exactly the L2 path (rep[2]/final-rep bookkeeping
//! carried between blocks): the frame is multi-block (~16 blocks) and contains
//! raw-fallback blocks whose matcher history must NOT leak into the next block.
//!
//! A byte-exact test is intentionally NOT included: rustdz does not byte-match
//! this C-reference frame (known issue L3, out of scope for 3.4.7.2).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::{Cursor, Read};

use zstd::bulk::{Decompressor, decompress};
use zstd::stream::read::Decoder;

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
fn golden_l2_2mb_text_roundtrips_via_bulk() {
    let input = text_data(2 * 1024 * 1024);
    let out = decompress(GOLDEN, input.len()).unwrap();
    assert_eq!(out, input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn golden_l2_2mb_text_roundtrips_via_stream() {
    let input = text_data(2 * 1024 * 1024);
    let mut d = Decoder::new(Cursor::new(GOLDEN));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn golden_l2_2mb_text_upper_bound_decodes() {
    let input = text_data(2 * 1024 * 1024);
    let size = Decompressor::upper_bound(GOLDEN).unwrap();
    assert_eq!(size, input.len());
    let out = decompress(GOLDEN, size).unwrap();
    assert_eq!(out, input);
}
