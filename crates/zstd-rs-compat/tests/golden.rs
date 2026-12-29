//! Golden-decompression fixtures ported from the zstd reference test suite.
//! Fixtures are committed under tests/data/golden/ and embedded via
//! `include_bytes!` so the tests do not depend on zstd-rs/.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::io::{Cursor, Read};

use zstd::Error;
use zstd::bulk::Decompressor;
use zstd::bulk::decompress;
use zstd::stream::read::Decoder;

const EMPTY_BLOCK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden/empty-block.zst"
));

#[test]
fn golden_empty_block_decodes_via_bulk() {
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    assert_eq!(size, 0);
    let out = decompress(EMPTY_BLOCK, 0).unwrap();
    assert_eq!(out, [], "empty-block frame must decode to zero bytes");
}

#[test]
fn golden_empty_block_decodes_via_stream() {
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    assert_eq!(size, 0);
    let mut d = Decoder::new(Cursor::new(EMPTY_BLOCK));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, [], "empty-block frame must decode to zero bytes");
}

#[test]
fn golden_empty_block_bulk_decompressor_upper_bound_matches_decoded_len() {
    let mut d = Decompressor::default();
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    let out = d.decompress(EMPTY_BLOCK, size).unwrap();
    assert_eq!(out.len(), size);
}

const RLE_FIRST_BLOCK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden/rle-first-block.zst"
));

#[test]
fn golden_rle_first_block_decodes_via_bulk() {
    let size = Decompressor::upper_bound(RLE_FIRST_BLOCK).expect("content size missing");
    let out = decompress(RLE_FIRST_BLOCK, size).unwrap();
    assert_eq!(out.len(), size);
    assert!(
        out.iter().all(|&b| b == 0),
        "rle-first-block frame must decode to zero bytes"
    );
}

#[test]
fn golden_rle_first_block_decodes_via_stream() {
    let size = Decompressor::upper_bound(RLE_FIRST_BLOCK).expect("content size missing");
    let mut d = Decoder::new(Cursor::new(RLE_FIRST_BLOCK));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), size);
    assert!(
        out.iter().all(|&b| b == 0),
        "rle-first-block frame must decode to zero bytes"
    );
}

const ZERO_SEQ_2B: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden/zeroSeq_2B.zst"
));

#[test]
fn golden_zero_seq_2b_decodes_via_bulk() {
    let size = Decompressor::upper_bound(ZERO_SEQ_2B).expect("content size missing");
    let out = decompress(ZERO_SEQ_2B, size).unwrap();
    assert_eq!(out, b"Hello World!\n");
}

#[test]
fn golden_zero_seq_2b_decodes_via_stream() {
    let size = Decompressor::upper_bound(ZERO_SEQ_2B).expect("content size missing");
    let mut d = Decoder::new(Cursor::new(ZERO_SEQ_2B));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), size);
    assert_eq!(out, b"Hello World!\n");
}

const BLOCK_128K: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden/block-128k.zst"
));

const BLOCK_128K_SHA256: &str = "672003418993584239ec5c79232de911699178ad820cd3ca9779abbfe7f7ba7d";

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut h = Sha256::new();
    h.update(data);
    let digest = h.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[test]
fn golden_block_128k_decodes_via_bulk() {
    let size = Decompressor::upper_bound(BLOCK_128K).expect("content size missing");
    let out = decompress(BLOCK_128K, size).unwrap();
    assert_eq!(out.len(), size);
    assert_eq!(sha256_hex(&out), BLOCK_128K_SHA256);
}

#[test]
fn golden_block_128k_decodes_via_stream() {
    let size = Decompressor::upper_bound(BLOCK_128K).expect("content size missing");
    let mut d = Decoder::new(Cursor::new(BLOCK_128K));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), size);
    assert_eq!(sha256_hex(&out), BLOCK_128K_SHA256);
}

const OFF0_BIN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden-errors/off0.bin.zst"
));

#[test]
fn golden_off0_bulk_decompressor_upper_bound_errors() {
    let Some(size) = Decompressor::upper_bound(OFF0_BIN) else {
        return;
    };
    let mut d = Decompressor::default();
    let out = d.decompress(OFF0_BIN, size);
    assert_matches!(
        out,
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "corrupt off0 frame must be rejected"
    );
}

#[test]
fn golden_off0_stream_decode_errors() {
    let mut d = Decoder::new(Cursor::new(OFF0_BIN));
    let mut out = Vec::new();
    let r = d.read_to_end(&mut out);
    assert_matches!(
        r,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block",
        "corrupt off0 frame must be rejected"
    );
}

const TRUNCATED_HUFF_STATE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden-errors/truncated_huff_state.zst"
));

#[test]
fn golden_truncated_huff_state_bulk_decompressor_errors() {
    let Some(size) = Decompressor::upper_bound(TRUNCATED_HUFF_STATE) else {
        return;
    };
    let mut d = Decompressor::default();
    let out = d.decompress(TRUNCATED_HUFF_STATE, size);
    assert_matches!(
        out,
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "corrupt truncated_huff_state frame must be rejected"
    );
}

#[test]
fn golden_truncated_huff_state_stream_decode_errors() {
    let mut d = Decoder::new(Cursor::new(TRUNCATED_HUFF_STATE));
    let mut out = Vec::new();
    let r = d.read_to_end(&mut out);
    assert_matches!(
        r,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block",
        "corrupt truncated_huff_state frame must be rejected"
    );
}

const ZERO_SEQ_EXTRANEOUS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/golden-errors/zeroSeq_extraneous.zst"
));

#[test]
fn golden_zero_seq_extraneous_bulk_decompressor_errors() {
    let Some(size) = Decompressor::upper_bound(ZERO_SEQ_EXTRANEOUS) else {
        return;
    };
    let mut d = Decompressor::default();
    let out = d.decompress(ZERO_SEQ_EXTRANEOUS, size);
    assert_matches!(
        out,
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "corrupt zeroSeq_extraneous frame must be rejected"
    );
}

#[test]
fn golden_zero_seq_extraneous_stream_decode_errors() {
    let mut d = Decoder::new(Cursor::new(ZERO_SEQ_EXTRANEOUS));
    let mut out = Vec::new();
    let r = d.read_to_end(&mut out);
    assert_matches!(
        r,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block",
        "corrupt zeroSeq_extraneous frame must be rejected"
    );
}
