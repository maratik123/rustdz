//! Bufferless decompression tests through the compat crate only.
//!
//! Exercises `zstd::decompress::buffered::BufferedDecompressor` (byte-by-byte
//! feeds, hint semantics, dict via `ref_dict`, multi-frame) and
//! `zstd::decompress::incremental::IncrementalDecoder` (exact `next_src_size`
//! feeds, partial header split, dict via `begin`, multi-frame).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::borrow::Cow;
use zstd::CancelFlag;
use zstd::bulk::{Compressor, compress};
use zstd::decompress::buffered::BufferedDecompressor;
use zstd::decompress::incremental::{IncrementalDecoder, Stage};
use zstd::dict::DictState;

fn feed_buffered(
    bd: &mut BufferedDecompressor<'_, &CancelFlag>,
    frame: &[u8],
    src_chunk: usize,
    dst_len: usize,
) -> Vec<u8> {
    let mut dst = vec![0u8; dst_len];
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut last = bd.feed(&[], &mut dst).unwrap();
    while pos < frame.len() {
        let end = (pos + src_chunk).min(frame.len());
        last = bd.feed(&frame[pos..end], &mut dst).unwrap();
        assert_eq!(last.consumed, end - pos);
        out.extend_from_slice(&dst[..last.produced]);
        pos = end;
    }
    while !last.frame_complete {
        last = bd.feed(&[], &mut dst).unwrap();
        assert_eq!(last.consumed, 0);
        out.extend_from_slice(&dst[..last.produced]);
    }
    assert_eq!(last.hint, 0);
    assert!(last.frame_complete);
    out
}

fn decode_incremental_exact(
    dec: &mut IncrementalDecoder<'_, &CancelFlag>,
    frame: &[u8],
) -> Vec<u8> {
    let mut dst = vec![0u8; 128 * 1024];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let need = dec.next_src_size();
        assert!(pos + need <= frame.len());
        let produced = dec
            .decompress_continue(&frame[pos..pos + need], &mut dst)
            .unwrap();
        out.extend_from_slice(&dst[..produced]);
        pos += need;
    }
    assert_eq!(pos, frame.len());
    assert_eq!(dec.stage(), Stage::FrameComplete);
    out
}

#[test]
fn buffered_byte_by_byte_feed_decodes_fully() {
    let data: Vec<u8> = (0..5_000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let frame = compress(&data, 3).unwrap();
    let flag = CancelFlag::default();
    let mut bd = BufferedDecompressor::new(false, None, false, &flag);
    let mut dst = vec![0u8; 16];
    let mut out = Vec::new();
    let mut last = bd.feed(&frame[..1], &mut dst).unwrap();
    assert_eq!(last.consumed, 1);
    assert_ne!(last.hint, 0);
    assert!(!last.frame_complete);
    out.extend_from_slice(&dst[..last.produced]);
    for byte in &frame[1..] {
        last = bd.feed(std::slice::from_ref(byte), &mut dst).unwrap();
        assert_eq!(last.consumed, 1);
        out.extend_from_slice(&dst[..last.produced]);
    }
    while !last.frame_complete {
        last = bd.feed(&[], &mut dst).unwrap();
        assert_eq!(last.consumed, 0);
        out.extend_from_slice(&dst[..last.produced]);
    }
    assert_eq!(last.hint, 0);
    assert!(last.frame_complete);
    assert_eq!(out, data);
}

#[test]
fn buffered_hint_zero_only_when_complete_and_flushed() {
    let data: Vec<u8> = (0..5_000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let frame = compress(&data, 3).unwrap();
    let flag = CancelFlag::default();
    let mut bd = BufferedDecompressor::new(false, None, false, &flag);
    let mut dst = vec![0u8; 64];
    let mut last = bd.feed(&frame[..1], &mut dst).unwrap();
    assert_ne!(last.hint, 0);
    assert!(!last.frame_complete);
    let mut pos = 1usize;
    while pos < frame.len() {
        let end = (pos + 8).min(frame.len());
        last = bd.feed(&frame[pos..end], &mut dst).unwrap();
        if pos + 8 < frame.len() {
            assert_ne!(last.hint, 0);
            assert!(!last.frame_complete);
        }
        pos = end;
    }
    while !last.frame_complete {
        last = bd.feed(&[], &mut dst).unwrap();
    }
    assert_eq!(last.hint, 0);
    assert!(last.frame_complete);
}

#[test]
fn buffered_multi_frame_without_explicit_begin() {
    let data1: Vec<u8> = (0..5_000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let data2: Vec<u8> = (0..3_000u32)
        .map(|i| u8::try_from(i % 197).unwrap())
        .collect();
    let frame1 = compress(&data1, 3).unwrap();
    let frame2 = compress(&data2, 3).unwrap();
    let flag = CancelFlag::default();
    let mut bd = BufferedDecompressor::new(false, None, false, &flag);
    assert_eq!(feed_buffered(&mut bd, &frame1, 7, 32), data1);
    assert_eq!(feed_buffered(&mut bd, &frame2, 5, 32), data2);
}

#[test]
fn buffered_dict_via_ref_dict() {
    let dict: &[u8] = b"shared dictionary content for buffered decoding";
    let data: &[u8] = b"shared dictionary content for buffered decoding, plus payload";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    let flag = CancelFlag::default();
    let mut bd = BufferedDecompressor::new(false, None, false, &flag);
    let state = DictState::Raw(Cow::Borrowed(dict));
    bd.ref_dict(Some(&state)).unwrap();
    assert_eq!(feed_buffered(&mut bd, &frame, 7, 64), data);
}

#[test]
fn incremental_partial_header_split_then_exact_feeds() {
    let data: &[u8] = b"hello";
    let frame = compress(data, 3).unwrap();
    let flag = CancelFlag::default();
    let mut dec = IncrementalDecoder::new(false, None, &flag);
    assert_eq!(dec.next_src_size(), 0);
    dec.begin(None).unwrap();
    assert_eq!(dec.next_src_size(), 5);
    let mut dst = [0u8; 16];
    assert_eq!(dec.decompress_continue(&frame[..5], &mut dst).unwrap(), 0);
    assert_eq!(dec.stage(), Stage::DecodeFrameHeader);
    assert!(dec.next_src_size() > 0);
    let mut out = Vec::new();
    let mut pos = 5usize;
    while dec.next_src_size() > 0 {
        let need = dec.next_src_size();
        assert!(pos + need <= frame.len());
        let produced = dec
            .decompress_continue(&frame[pos..pos + need], &mut dst)
            .unwrap();
        out.extend_from_slice(&dst[..produced]);
        pos += need;
    }
    assert_eq!(pos, frame.len());
    assert_eq!(dec.stage(), Stage::FrameComplete);
    assert_eq!(out, data);
}

#[test]
fn incremental_exact_feeds_decode_compressed_block() {
    let data: Vec<u8> = (0..20_000u32)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let frame = compress(&data, 3).unwrap();
    let flag = CancelFlag::default();
    let mut dec = IncrementalDecoder::new(false, None, &flag);
    dec.begin(None).unwrap();
    assert_eq!(decode_incremental_exact(&mut dec, &frame), data);
}

#[test]
fn incremental_dict_via_begin() {
    let dict: &[u8] = b"shared dictionary content for incremental decoding";
    let data: &[u8] = b"shared dictionary content for incremental decoding, plus payload";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    let flag = CancelFlag::default();
    let mut dec = IncrementalDecoder::new(false, None, &flag);
    let state = DictState::Raw(Cow::Borrowed(dict));
    dec.begin(Some(&state)).unwrap();
    assert_eq!(decode_incremental_exact(&mut dec, &frame), data);
}

#[test]
fn incremental_multi_frame_with_explicit_begin() {
    let data1: &[u8] = b"first frame payload";
    let data2: &[u8] = b"second frame payload";
    let frame1 = compress(data1, 3).unwrap();
    let frame2 = compress(data2, 3).unwrap();
    let flag = CancelFlag::default();
    let mut dec = IncrementalDecoder::new(false, None, &flag);
    dec.begin(None).unwrap();
    assert_eq!(decode_incremental_exact(&mut dec, &frame1), data1);
    dec.begin(None).unwrap();
    assert_eq!(decode_incremental_exact(&mut dec, &frame2), data2);
}
