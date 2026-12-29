//! Empty-frame round-trip tests (Phase 3.4 subtask 3.4.2).
//!
//! Ported in spirit from the zstd-rs behavior: compressing an empty input and
//! decompressing the result yields an empty output, via the public bulk API.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use zstd::bulk::{Compressor, Decompressor, compress, decompress};

#[test]
fn empty_input_roundtrip_at_several_levels() {
    for level in [0, 1, 3, 7, 10, 19, 22] {
        let frame = compress(&[], level).unwrap();
        let out = decompress(&frame, 0).unwrap();
        assert_eq!(out, [], "expected empty output (level {level})");
    }
}

#[test]
fn empty_input_roundtrip_via_compressor_and_decompressor() {
    for level in [1, 3, 22] {
        let mut c = Compressor::new(level).unwrap();
        let frame = c.compress(&[]).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 0).unwrap();
        assert_eq!(out, [], "expected empty output (level {level})");
    }
}

#[test]
fn empty_input_roundtrip_via_buffered_paths() {
    let mut dest = vec![0u8; zstd::compress_bound(0).unwrap()];
    let n = zstd::bulk::compress_to_buffer(&[], &mut dest, 3).unwrap();
    let mut out = vec![0u8; 1];
    let m = zstd::bulk::decompress_to_buffer(&dest[..n], &mut out).unwrap();
    assert_eq!(m, 0);
}
