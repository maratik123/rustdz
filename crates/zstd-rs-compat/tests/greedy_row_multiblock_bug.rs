//! Regression test for the multi-block Greedy row encode failure.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::num::NonZeroU8;
use zstd::bulk::Compressor;
use zstd::parameters::{CParameter, Strategy};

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

/// Multi-block (> 128 KiB) Greedy row encode — must succeed.
#[test]
fn greedy_row_multi_block_succeeds() {
    let data = text_data(160_000);
    let mut c = Compressor::new(3).unwrap();
    c.window_log(NonZeroU8::new(16)).unwrap();
    c.set_parameter(CParameter::Strategy(Strategy::Greedy))
        .unwrap();
    let res = c.compress(&data);
    assert_matches!(res, Ok(_));
}
