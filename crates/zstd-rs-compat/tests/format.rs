//! Format-layer integration tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::num::NonZeroU32;
use zstd::Error;
use zstd::format::checksum::{checksum, parse_checksum, verify_checksum, write_checksum};
use zstd::format::content_size::content_size_fcs;
use zstd::format::content_size::parse::parse_content_size;
use zstd::format::content_size::write::write_content_size;
use zstd::format::header::FrameHeader;
use zstd::format::header::parse::parse_header;
use zstd::format::header::write::write_header;
use zstd::format::magic::{check_magic, write_magic};

#[test]
fn header_roundtrip() {
    let header = FrameHeader {
        window_size: 1 << 20,
        single_segment: false,
        checksum: false,
        content_size: Some(1 << 20),
        dict_id: None,
    };
    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out).unwrap();
    check_magic(&out).unwrap();
    let (parsed, rest) = parse_header(&out[4..]).unwrap();
    assert_eq!(rest, []);
    assert_eq!(parsed, header);
}

#[test]
fn content_size_roundtrip() {
    // (size, single_segment): small sizes only round-trip via single_segment.
    let cases = [
        (None, false),
        (Some(42), true),
        (Some(256), false),
        (Some(65536 + 256), false),
        (Some(0xFFFF_FFFF), false),
        (Some(u64::MAX), false),
    ];
    for (size, single_segment) in cases {
        let fcs = content_size_fcs(size, single_segment);
        let mut out = Vec::new();
        write_content_size(size, single_segment, &mut out).unwrap();
        let (parsed, rest) = parse_content_size(single_segment, fcs, &out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed, size);
    }
}

#[test]
fn checksum_roundtrip() {
    let data = b"hello";
    let c = checksum(data);
    let mut out = Vec::new();
    write_checksum(c, &mut out);
    assert_eq!(parse_checksum(&out).unwrap(), c);
    assert_matches!(verify_checksum(data, c), Ok(()));
    assert_matches!(
        verify_checksum(data, c ^ 1),
        Err(e) if matches!(e, Error::ChecksumMismatch) && e.to_string() == "checksum mismatch"
    );
}

#[test]
fn header_roundtrip_single_segment_and_dict_id() {
    let header = FrameHeader {
        window_size: 42,
        single_segment: true,
        checksum: true,
        content_size: Some(42),
        dict_id: NonZeroU32::new(7),
    };
    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out).unwrap();
    let (parsed, rest) = parse_header(&out[4..]).unwrap();
    assert_eq!(rest, []);
    assert_eq!(parsed, header);
}

#[test]
fn header_roundtrip_large_content_size_and_checksum() {
    let header = FrameHeader {
        window_size: 1 << 20,
        single_segment: false,
        checksum: true,
        content_size: Some(0xFFFF_FFFF),
        dict_id: NonZeroU32::new(0xFFFF_FFFF),
    };
    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out).unwrap();
    let (parsed, rest) = parse_header(&out[4..]).unwrap();
    assert_eq!(rest, []);
    assert_eq!(parsed, header);
}

#[test]
fn header_parse_rejects_unknown_size_non_single_segment() {
    // FCS=0 with non-single-segment must yield content_size = None, not Some(0).
    let bytes = [0x00, 0x00]; // descriptor: no dict, no checksum, no single segment, FCS=0; window descriptor 0
    let (parsed, rest) = parse_header(&bytes).unwrap();
    assert_eq!(rest, []);
    assert_eq!(parsed.content_size, None);
    assert!(!parsed.single_segment);
}

#[test]
fn content_size_non_single_segment_small_size_is_unknown() {
    // C reference: a small size in a multi-segment frame is encoded as FCS 0
    // (unknown) — no content-size field is written.
    assert_eq!(content_size_fcs(Some(42), false), 0);
    let mut out = Vec::new();
    write_content_size(Some(42), false, &mut out).unwrap();
    assert_eq!(out, []);
}
