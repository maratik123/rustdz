//! Golden verification for row-scaffold persistence: Greedy/Lazy/Lazy2 row
//! matchfinder (window log > 14) across single-block and multi-block encodes.
//! Byte-exact determinism and identity across repeated calls on a reused
//! compressor (persistent workspace), plus sequential vs MT dispatch identity.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::num::NonZeroU8;
use zstd::bulk::{Compressor, decompress};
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

fn row_encode(data: &[u8], strategy: Strategy, workers: Option<u32>) -> Vec<u8> {
    let mut c = Compressor::new(3).unwrap();
    c.window_log(NonZeroU8::new(16)).unwrap();
    c.set_parameter(CParameter::Strategy(strategy)).unwrap();
    if let Some(w) = workers {
        c.multithread(Some(w));
    }
    c.compress(data).unwrap()
}

#[test]
fn row_strategy_single_block_deterministic() {
    let data = text_data(20_000); // fits in one block
    for strategy in [Strategy::Greedy, Strategy::Lazy, Strategy::Lazy2] {
        let a = row_encode(&data, strategy, None);
        let b = row_encode(&data, strategy, None);
        assert_eq!(
            a, b,
            "single-block row encode not deterministic for {strategy:?}"
        );
        // Reused compressor: persistence across calls must be byte-identical.
        let mut c = Compressor::new(3).unwrap();
        c.window_log(NonZeroU8::new(16)).unwrap();
        c.set_parameter(CParameter::Strategy(strategy)).unwrap();
        let first = c.compress(&data).unwrap();
        let second = c.compress(&data).unwrap();
        assert_eq!(
            first, a,
            "fresh vs reused compressor mismatch for {strategy:?}"
        );
        assert_eq!(
            second, a,
            "repeated call on reused compressor mismatch for {strategy:?}"
        );
        let decoded = decompress(&a, data.len()).unwrap();
        assert_eq!(decoded, data, "roundtrip mismatch for {strategy:?}");
    }
}

#[test]
fn row_strategy_multi_block_deterministic() {
    // Multi-block encode (> 128 KiB): spanned blocks exercised on one job.
    let data = text_data(160_000);
    for strategy in [Strategy::Greedy, Strategy::Lazy, Strategy::Lazy2] {
        let a = row_encode(&data, strategy, None);
        let mut c = Compressor::new(3).unwrap();
        c.window_log(NonZeroU8::new(16)).unwrap();
        c.set_parameter(CParameter::Strategy(strategy)).unwrap();
        let first = c.compress(&data).unwrap();
        let second = c.compress(&data).unwrap();
        assert_eq!(
            first, a,
            "fresh vs reused compressor mismatch (multi-block) for {strategy:?}"
        );
        assert_eq!(
            second, a,
            "repeated multi-block call mismatch for {strategy:?}"
        );
        // Sequential vs MT dispatch (jobs split across blocks)
        let seq_1 = row_encode(&data, strategy, Some(1));
        let seq_2 = row_encode(&data, strategy, Some(2));
        assert_eq!(seq_1, seq_2, "MT(1) vs MT(2) mismatch for {strategy:?}");
        let decoded = decompress(&a, data.len()).unwrap();
        assert_eq!(
            decoded, data,
            "roundtrip mismatch (multi-block) for {strategy:?}"
        );
    }
}

#[test]
fn row_strategy_single_block_mt_identity() {
    let data = text_data(40_000);
    for strategy in [Strategy::Greedy, Strategy::Lazy, Strategy::Lazy2] {
        let mt1 = row_encode(&data, strategy, Some(1));
        let mt2 = row_encode(&data, strategy, Some(2));
        assert_eq!(
            mt1, mt2,
            "single-block MT(1) vs MT(2) mismatch for {strategy:?}"
        );
        let decoded = decompress(&mt1, data.len()).unwrap();
        assert_eq!(decoded, data, "roundtrip mismatch for {strategy:?}");
    }
}
