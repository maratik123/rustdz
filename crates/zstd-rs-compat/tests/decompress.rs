//! Decode-only tests for the decompression path (bulk and stream).
//!
//! Round-trip tests (compress -> decompress) are deferred to Phase 3,
//! where compression is implemented.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
mod common;

use std::assert_matches;
use std::io::{Cursor, Read};

use common::{compressed_frame, raw_frame, raw_frame_with_header, rle_frame, skippable_frame};
use zstd::Error;
use zstd::bulk::Decompressor;
use zstd::bulk::decompress;
use zstd::stream::read::Decoder;

#[test]
fn bulk_decodes_valid_raw_frame() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, 11).unwrap();
    assert_eq!(out, b"hello world");
}

#[test]
fn bulk_decodes_empty_frame() {
    let frame = raw_frame(&[], false);
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, 0).unwrap();
    assert_eq!(out, []);
}

#[test]
fn bulk_decodes_rle_frame() {
    let frame = rle_frame(0xAB, 7);
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, 7).unwrap();
    assert_eq!(out, vec![0xAB; 7]);
}

#[test]
fn bulk_checksum_ok() {
    let frame = raw_frame(b"checksum me", true);
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, 12).unwrap();
    assert_eq!(out, b"checksum me");
}

#[test]
fn bulk_checksum_mismatch_errors() {
    let mut frame = raw_frame(b"checksum me", true);
    let n = frame.len();
    frame[n - 1] ^= 0xFF;
    let mut d = Decompressor::default();
    assert_matches!(
        d.decompress(&frame, 12),
        Err(e) if matches!(e, Error::ChecksumMismatch) && e.to_string() == "checksum mismatch"
    );
}

#[test]
fn bulk_skippable_frame_is_skipped() {
    let mut data = skippable_frame(b"ignored");
    data.extend_from_slice(&raw_frame(b"real", false));
    let mut d = Decompressor::default();
    let out = d.decompress(&data, 4).unwrap();
    assert_eq!(out, b"real");
}

#[test]
fn bulk_invalid_magic_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[0] ^= 0xFF;
    let mut d = Decompressor::default();
    assert_matches!(
        d.decompress(&frame, 5),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}

#[test]
fn bulk_truncated_frame_errors() {
    let frame = raw_frame(b"hello world", false);
    let truncated = &frame[..frame.len() - 3];
    let mut d = Decompressor::default();
    assert_matches!(
        d.decompress(truncated, 11),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
}

#[test]
fn bulk_decompress_to_buffer_writes_and_returns_len() {
    let frame = raw_frame(b"buf", false);
    let mut d = Decompressor::default();
    let mut dest = vec![0u8; 8];
    let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
    assert_eq!(n, 3);
    assert_eq!(&dest[..n], b"buf");
}

#[test]
fn bulk_upper_bound_returns_content_size() {
    let frame = raw_frame(b"hello", false);
    assert_eq!(Decompressor::upper_bound(&frame), Some(5));
}

#[test]
fn bulk_decompress_function_decodes() {
    let frame = raw_frame(b"hello", false);
    let out = decompress(&frame, 5).unwrap();
    assert_eq!(out, b"hello");
}

#[test]
fn stream_reads_valid_frame() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decoder::new(Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"hello world");
}

#[test]
fn stream_reads_empty_frame() {
    let frame = raw_frame(&[], false);
    let mut d = Decoder::new(Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, []);
}

#[test]
fn stream_checksum_mismatch_errors() {
    let mut frame = raw_frame(b"checksum me", true);
    let n = frame.len();
    frame[n - 1] ^= 0xFF;
    let mut d = Decoder::new(Cursor::new(frame));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "checksum mismatch"
    );
}

#[test]
fn stream_skippable_frame_is_skipped() {
    let mut data = skippable_frame(b"ignored");
    data.extend_from_slice(&raw_frame(b"real", false));
    let mut d = Decoder::new(Cursor::new(data));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"real");
}

#[test]
fn stream_invalid_magic_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[0] ^= 0xFF;
    let mut d = Decoder::new(Cursor::new(frame));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn stream_single_frame_rejects_multi_frame_input() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(Cursor::new(data)).single_frame();
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn stream_single_frame_accepts_single_frame_input() {
    let data = raw_frame(b"first", false);
    let mut d = Decoder::new(Cursor::new(data)).single_frame();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"first");
}

#[test]
fn bulk_decodes_compressed_frame() {
    let frame = compressed_frame(b"hello");
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, 5).unwrap();
    assert_eq!(out, b"hello");
}

#[test]
fn bulk_upper_bound_invalid_data_returns_none() {
    assert_eq!(Decompressor::upper_bound(&[0xFF; 32]), None);
}

#[test]
fn bulk_upper_bound_empty_data_returns_none() {
    assert_eq!(Decompressor::upper_bound(&[]), None);
}

#[test]
fn bulk_upper_bound_truncated_frame_returns_none() {
    let frame = raw_frame(b"hello world", false);
    let truncated = &frame[..frame.len() - 1];
    assert_eq!(Decompressor::upper_bound(truncated), None);
}

#[test]
fn bulk_decompress_capacity_below_content_size_errors() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decompressor::default();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn bulk_decompress_to_buffer_insufficient_buffer_errors() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decompressor::default();
    // fixed-length slice destination: undersized must error
    let mut dest = [0u8; 5];
    let err = d.decompress_to_buffer(&frame, &mut dest).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
    // growable Vec destination: grows, must succeed
    let mut vdest = vec![0u8; 5];
    let n = d.decompress_to_buffer(&frame, &mut vdest).unwrap();
    assert_eq!(n, 11);
    assert_eq!(&vdest[..n], b"hello world");
    assert_eq!(vdest.len(), 11);
}

#[test]
fn bulk_concatenated_frames_decode() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decompressor::default();
    let out = d.decompress(&data, 11).unwrap();
    assert_eq!(out, b"firstsecond");
}

#[test]
fn bulk_concatenated_frames_upper_bound_sums() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    assert_eq!(Decompressor::upper_bound(&data), Some(11));
}

#[test]
fn stream_multi_frame_read_to_end_decodes_all_frames() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    data.extend_from_slice(&raw_frame(b"third", false));
    let mut d = Decoder::new(Cursor::new(data));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"firstsecondthird");
}

#[test]
fn stream_empty_input_errors_not_panics() {
    let mut d = Decoder::new(Cursor::new(Vec::new()));
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_read_in_parts_matches_read_to_end() {
    let mut data = raw_frame(b"hello world", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(Cursor::new(data));
    let mut out = Vec::new();
    let mut buf = [0u8; 3];
    loop {
        let n = d.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, b"hello worldsecond");
}

#[test]
fn stream_single_frame_rejects_multi_frame_input_in_parts() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(Cursor::new(data)).single_frame();
    let mut out = Vec::new();
    let mut buf = [0u8; 2];
    let err = loop {
        let n = d.read(&mut buf);
        match n {
            Ok(0) => break None,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) => break Some(e),
        }
    };
    assert!(err.is_some());
    assert_eq!(out, []);
}

#[test]
fn bulk_bad_block_type_errors() {
    // Reserved block type (3).
    let frame = raw_frame_with_header(1u32 | (3u32 << 1) | (1u32 << 3), b"x");
    let mut d = Decompressor::default();
    let err = d.decompress(&frame, 1).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidBlock if err.to_string() == "invalid block"
    );
}

#[test]
fn bulk_bad_block_size_errors() {
    // Raw block size exceeds window size (1 KB single segment).
    let frame = raw_frame_with_header(1u32 | (2_000u32 << 3), b"x");
    let mut d = Decompressor::default();
    let err = d.decompress(&frame, 2_000).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidBlock if err.to_string() == "invalid block"
    );
}

#[test]
fn bulk_bad_descriptor_reserved_bit_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[4] |= 0x08; // reserved descriptor bit
    let mut d = Decompressor::default();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidHeader if err.to_string() == "invalid frame header"
    );
}

#[test]
fn bulk_bad_descriptor_dict_code_errors() {
    // dict_code = 3 (4-byte dict ID) but missing dict ID bytes.
    let mut frame = raw_frame(b"hello", false);
    frame[4] = 0x20 | 0x03;
    let mut d = Decompressor::default();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidBlock if err.to_string() == "invalid block"
    );
}

#[test]
fn bulk_truncated_mid_block_errors() {
    let frame = raw_frame(b"hello world", false);
    // Cut inside the raw block content (1 byte short).
    let truncated = &frame[..frame.len() - 1];
    let mut d = Decompressor::default();
    let err = d.decompress(truncated, 11).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidBlock if err.to_string() == "invalid block"
    );
}

#[test]
fn stream_truncated_mid_block_errors() {
    let frame = raw_frame(b"hello world", false);
    let truncated = &frame[..frame.len() - 1];
    let mut d = Decoder::new(Cursor::new(truncated));
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_trailing_garbage_after_frame_errors() {
    let mut data = raw_frame(b"hello", false);
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    let mut d = Decompressor::default();
    let err = d.decompress(&data, 5).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidHeader if err.to_string() == "invalid frame header"
    );
}

#[test]
fn stream_trailing_garbage_after_frame_errors() {
    let mut data = raw_frame(b"hello", false);
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    let mut d = Decoder::new(Cursor::new(data));
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_invalid_frame_errors_not_panics() {
    // Invalid frame data via Decoder must produce an error, not a panic.
    let data = &[1u8, 2u8, 3u8, 4u8, 5u8];
    let mut d = Decoder::new(Cursor::new(data));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn stream_incomplete_frame_errors_not_panics() {
    // Truncated valid frame via Decoder must produce an error, not a panic.
    let frame = raw_frame(b"This is a regular string", false);
    let truncated = &frame[..frame.len() / 2];
    let mut d = Decoder::new(Cursor::new(truncated));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn stream_read_to_end_leaves_no_padding_on_error() {
    let content = vec![7u8; 1000];
    let frame = raw_frame(&content, false);
    let truncated = &frame[..frame.len() / 2];

    let mut output = Vec::with_capacity(6 + content.len());
    output.extend_from_slice(b"prefix");
    let mut d = Decoder::new(Cursor::new(truncated));

    assert_matches!(
        d.read_to_end(&mut output),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
    assert_eq!(&output[..6], b"prefix");
    assert!(
        content.starts_with(&output[6..]),
        "padding leaked into the output"
    );
}

#[test]
fn bulk_decompress_impossible_capacity_errors() {
    let err = decompress(&[0u8], usize::MAX).unwrap_err();
    assert_matches!(
        err,
        Error::OutOfMemory(_) if err.to_string()
            == "out of memory: memory allocation failed because the computed capacity exceeded the collection's maximum"
    );
}
