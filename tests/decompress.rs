//! Decode-only tests for the decompression path (bulk and stream).
//!
//! Round-trip tests (compress -> decompress) are deferred to Phase 3,
//! where compression is implemented.

use std::io::{Cursor, Read};

use rustdz::bulk::Decompressor;
use rustdz::{Decoder, decompress};

const MAGIC: u32 = 0xFD2F_B528;
const SKIPPABLE_MAGIC: u32 = 0x184D_2A50;

fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    let mut descriptor = 0x20; // single segment
    if with_checksum {
        descriptor |= 0x04;
    }
    out.push(descriptor);
    out.push(u8::try_from(content.len()).unwrap());
    let size = u32::try_from(content.len()).unwrap();
    let block_header = 1u32 | (size << 3);
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    out.extend_from_slice(content);
    if with_checksum {
        let checksum =
            u32::try_from(xxhash_rust::xxh64::xxh64(content, 0) & u64::from(u32::MAX)).unwrap();
        out.extend_from_slice(&checksum.to_le_bytes());
    }
    out
}

fn rle_frame(byte: u8, count: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.push(0x20);
    out.push(u8::try_from(count).unwrap());
    let block_header = 1u32 | (1u32 << 1) | (count << 3);
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    out.push(byte);
    out
}

fn skippable_frame(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&SKIPPABLE_MAGIC.to_le_bytes());
    out.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
    out.extend_from_slice(content);
    out
}

#[test]
fn bulk_decodes_valid_raw_frame() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decompressor::new().unwrap();
    let out = d.decompress(&frame, 11).unwrap();
    assert_eq!(out, b"hello world");
}

#[test]
fn bulk_decodes_empty_frame() {
    let frame = raw_frame(&[], false);
    let mut d = Decompressor::new().unwrap();
    let out = d.decompress(&frame, 0).unwrap();
    assert_eq!(out, []);
}

#[test]
fn bulk_decodes_rle_frame() {
    let frame = rle_frame(0xAB, 7);
    let mut d = Decompressor::new().unwrap();
    let out = d.decompress(&frame, 7).unwrap();
    assert_eq!(out, vec![0xAB; 7]);
}

#[test]
fn bulk_checksum_ok() {
    let frame = raw_frame(b"checksum me", true);
    let mut d = Decompressor::new().unwrap();
    let out = d.decompress(&frame, 12).unwrap();
    assert_eq!(out, b"checksum me");
}

#[test]
fn bulk_checksum_mismatch_errors() {
    let mut frame = raw_frame(b"checksum me", true);
    let n = frame.len();
    frame[n - 1] ^= 0xFF;
    let mut d = Decompressor::new().unwrap();
    assert!(d.decompress(&frame, 12).is_err());
}

#[test]
fn bulk_skippable_frame_is_skipped() {
    let mut data = skippable_frame(b"ignored");
    data.extend_from_slice(&raw_frame(b"real", false));
    let mut d = Decompressor::new().unwrap();
    let out = d.decompress(&data, 4).unwrap();
    assert_eq!(out, b"real");
}

#[test]
fn bulk_invalid_magic_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[0] ^= 0xFF;
    let mut d = Decompressor::new().unwrap();
    assert!(d.decompress(&frame, 5).is_err());
}

#[test]
fn bulk_truncated_frame_errors() {
    let frame = raw_frame(b"hello world", false);
    let truncated = &frame[..frame.len() - 3];
    let mut d = Decompressor::new().unwrap();
    assert!(d.decompress(truncated, 11).is_err());
}

#[test]
fn bulk_decompress_to_buffer_writes_and_returns_len() {
    let frame = raw_frame(b"buf", false);
    let mut d = Decompressor::new().unwrap();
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
    let mut d = Decoder::new(Cursor::new(frame)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"hello world");
}

#[test]
fn stream_reads_empty_frame() {
    let frame = raw_frame(&[], false);
    let mut d = Decoder::new(Cursor::new(frame)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, []);
}

#[test]
fn stream_checksum_mismatch_errors() {
    let mut frame = raw_frame(b"checksum me", true);
    let n = frame.len();
    frame[n - 1] ^= 0xFF;
    let mut d = Decoder::new(Cursor::new(frame)).unwrap();
    let mut out = Vec::new();
    assert!(d.read_to_end(&mut out).is_err());
}

#[test]
fn stream_skippable_frame_is_skipped() {
    let mut data = skippable_frame(b"ignored");
    data.extend_from_slice(&raw_frame(b"real", false));
    let mut d = Decoder::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"real");
}

#[test]
fn stream_invalid_magic_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[0] ^= 0xFF;
    let mut d = Decoder::new(Cursor::new(frame)).unwrap();
    let mut out = Vec::new();
    assert!(d.read_to_end(&mut out).is_err());
}

#[test]
fn stream_single_frame_rejects_multi_frame_input() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(Cursor::new(data)).unwrap().single_frame();
    let mut out = Vec::new();
    assert!(d.read_to_end(&mut out).is_err());
}

#[test]
fn stream_single_frame_accepts_single_frame_input() {
    let data = raw_frame(b"first", false);
    let mut d = Decoder::new(Cursor::new(data)).unwrap().single_frame();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"first");
}

fn compressed_frame(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.push(0x20);
    out.push(u8::try_from(content.len()).unwrap());
    let size = u32::try_from(content.len()).unwrap();
    let block_header = 1u32 | (2u32 << 1) | ((size + 2) << 3);
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    let literals_header = u8::try_from(size << 3).unwrap();
    out.push(literals_header);
    out.extend_from_slice(content);
    out.push(0); // no sequences
    out
}

#[test]
fn bulk_decodes_compressed_frame() {
    let frame = compressed_frame(b"hello");
    let mut d = Decompressor::new().unwrap();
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
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    let msg = err.to_string();
    assert!(msg.contains("11"), "{msg}");
    assert!(msg.contains('5'), "{msg}");
}

#[test]
fn bulk_decompress_to_buffer_insufficient_buffer_errors() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decompressor::new().unwrap();
    let mut dest = vec![0u8; 5];
    let err = d.decompress_to_buffer(&frame, &mut dest).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_concatenated_frames_decode() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decompressor::new().unwrap();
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
    let mut d = Decoder::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"firstsecondthird");
}

#[test]
fn stream_empty_input_errors_not_panics() {
    let mut d = Decoder::new(Cursor::new(Vec::new())).unwrap();
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_read_in_parts_matches_read_to_end() {
    let mut data = raw_frame(b"hello world", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(Cursor::new(data)).unwrap();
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
    let mut d = Decoder::new(Cursor::new(data)).unwrap().single_frame();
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

fn raw_frame_with_header(block_header: u32, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.push(0x20);
    out.push(u8::try_from(content.len()).unwrap());
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    out.extend_from_slice(content);
    out
}

#[test]
fn bulk_bad_block_type_errors() {
    // Reserved block type (3).
    let frame = raw_frame_with_header(1u32 | (3u32 << 1) | (1u32 << 3), b"x");
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&frame, 1).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_bad_block_size_errors() {
    // Raw block size exceeds window size (1 KB single segment).
    let frame = raw_frame_with_header(1u32 | (2_000u32 << 3), b"x");
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&frame, 2_000).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_bad_descriptor_reserved_bit_errors() {
    let mut frame = raw_frame(b"hello", false);
    frame[4] |= 0x08; // reserved descriptor bit
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_bad_descriptor_dict_code_errors() {
    // dict_code = 3 (4-byte dict ID) but missing dict ID bytes.
    let mut frame = raw_frame(b"hello", false);
    frame[4] = 0x20 | 0x03;
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&frame, 5).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_truncated_mid_block_errors() {
    let frame = raw_frame(b"hello world", false);
    // Cut inside the raw block content (1 byte short).
    let truncated = &frame[..frame.len() - 1];
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(truncated, 11).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_truncated_mid_block_errors() {
    let frame = raw_frame(b"hello world", false);
    let truncated = &frame[..frame.len() - 1];
    let mut d = Decoder::new(Cursor::new(truncated)).unwrap();
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn bulk_trailing_garbage_after_frame_errors() {
    let mut data = raw_frame(b"hello", false);
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    let mut d = Decompressor::new().unwrap();
    let err = d.decompress(&data, 5).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_trailing_garbage_after_frame_errors() {
    let mut data = raw_frame(b"hello", false);
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    let mut d = Decoder::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}
