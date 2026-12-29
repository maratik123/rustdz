//! Round-trip core-compressor tests (Phase 3, subtask 3.1.5).
//!
//! Ported in spirit from the zstd-rs compress tests: compress with the core
//! encoder, then decompress with the already-implemented decoder and compare.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use rustdz::bulk::decompress;
use rustdz::compress::encode_frame;
use std::assert_matches;

fn roundtrip(data: &[u8], with_checksum: bool) -> Vec<u8> {
    let frame = encode_frame(data, with_checksum, 3).unwrap();
    decompress(&frame, data.len()).unwrap()
}

#[test]
fn roundtrip_empty_input() {
    assert_eq!(roundtrip(&[], false), []);
    assert_eq!(roundtrip(&[], true), []);
}

#[test]
fn roundtrip_single_block() {
    let data = b"hello world, this is a small compressed payload";
    assert_eq!(roundtrip(data, false), data);
    assert_eq!(roundtrip(data, true), data);
}

#[test]
fn roundtrip_rle_like_data() {
    let data = vec![0xAA; 10_000];
    assert_eq!(roundtrip(&data, true), data);
}

#[test]
fn roundtrip_compressible_text() {
    let mut data = Vec::new();
    for i in 0..500u32 {
        data.extend_from_slice(
            format!("line {i:04}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
    }
    assert_eq!(roundtrip(&data, true), data);
}

#[test]
fn roundtrip_incompressible_data() {
    // Deterministic pseudo-random-ish bytes that do not match.
    let mut data = Vec::new();
    let mut x = 0x1234_5678u32;
    for _ in 0..4096 {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        data.push((x >> 24) as u8);
    }
    assert_eq!(roundtrip(&data, true), data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn roundtrip_boundary_one_block() {
    // Exactly one 128 KiB block.
    let data = vec![b'a'; 131_072];
    assert_eq!(roundtrip(&data, false), data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn roundtrip_multi_block() {
    // Two full blocks plus a tail.
    let mut data = Vec::new();
    for i in 0..131_072u32 * 2 + 5_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    assert_eq!(roundtrip(&data, true), data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn roundtrip_multi_block_checksum_verified() {
    let mut data = Vec::new();
    for i in 0..300_000u32 {
        data.push((i % 251) as u8);
    }
    assert_eq!(roundtrip(&data, true), data);
}

#[test]
fn different_levels_produce_different_frames() {
    let mut data = Vec::new();
    for i in 0..1000u32 {
        data.extend_from_slice(
            format!("line {i:05}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
    }
    let frames = [1, 3, 10].map(|level| encode_frame(&data, false, level).unwrap());
    assert_ne!(frames[0], frames[1]);
    assert_ne!(frames[1], frames[2]);
}

#[test]
fn out_of_range_level_errors() {
    let err = encode_frame(b"hello", false, 23).unwrap_err();
    assert_matches!(
        err,
        rustdz::error::Error::InvalidLevel(23)
            if err.to_string() == "invalid compression level: 23"
    );
}

#[test]
fn level_zero_uses_default() {
    let data = b"some compressible payload payload payload payload payload";
    assert_eq!(
        encode_frame(data, false, 0).unwrap(),
        encode_frame(data, false, 3).unwrap()
    );
}
