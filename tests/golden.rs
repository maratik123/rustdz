//! Golden-decompression fixtures ported from the zstd reference test suite.
//! Fixtures are committed under tests/data/golden/ and embedded via
//! `include_bytes!` so the tests do not depend on zstd-rs/.

use std::io::{Cursor, Read};

use rustdz::bulk::decompress;
use rustdz::bulk::decompressor::Decompressor;
use rustdz::stream::read::Decoder;

const EMPTY_BLOCK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/golden/empty-block.zst"
));

#[test]
fn golden_empty_block_decodes_via_bulk() {
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    let out = decompress(EMPTY_BLOCK, size).unwrap();
    assert_eq!(out.len(), size);
    assert!(
        out.is_empty(),
        "empty-block frame must decode to zero bytes"
    );
}

#[test]
fn golden_empty_block_decodes_via_stream() {
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    let mut d = Decoder::new(Cursor::new(EMPTY_BLOCK)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), size);
    assert!(
        out.is_empty(),
        "empty-block frame must decode to zero bytes"
    );
}

#[test]
fn golden_empty_block_bulk_decompressor_upper_bound_matches_decoded_len() {
    let mut d = Decompressor::new().unwrap();
    let size = Decompressor::upper_bound(EMPTY_BLOCK).expect("content size missing");
    let out = d.decompress(EMPTY_BLOCK, size).unwrap();
    assert_eq!(out.len(), size);
}

const RLE_FIRST_BLOCK: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/golden/rle-first-block.zst"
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
    let mut d = Decoder::new(Cursor::new(RLE_FIRST_BLOCK)).unwrap();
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
    "/tests/data/golden/zeroSeq_2B.zst"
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
    let mut d = Decoder::new(Cursor::new(ZERO_SEQ_2B)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), size);
    assert_eq!(out, b"Hello World!\n");
}
