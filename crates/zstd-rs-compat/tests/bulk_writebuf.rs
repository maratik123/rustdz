//! Bulk `WriteBuf` path tests (Phase 5, subtasks 5.1.1/5.1.2).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use zstd::bulk::{Compressor, Decompressor, compress, compress_to_buffer, decompress};

#[test]
fn compress_to_buffer_writes_into_exact_destination() {
    let data = b"exact destination exact destination exact destination";
    let frame = compress(data, 3).unwrap();
    let mut dest = vec![0u8; frame.len()];
    let n = compress_to_buffer(data, &mut dest, 3).unwrap();
    assert_eq!(n, frame.len());
    assert_eq!(&dest[..n], &frame[..n]);
}

#[test]
fn compress_to_buffer_does_not_touch_slack_beyond_frame() {
    let data = b"slack-destination test payload";
    let frame = compress(data, 3).unwrap();
    let mut dest = vec![0xFFu8; frame.len() + 16];
    let n = compress_to_buffer(data, &mut dest, 3).unwrap();
    assert_eq!(n, frame.len());
    assert!(dest[n..].iter().all(|&b| b == 0xFF));
    let out = decompress(&dest[..n], data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn compress_to_buffer_with_dictionary_direct_write() {
    let dict = b"raw dictionary context shared by the data";
    let data = b"raw dictionary context shared by the data";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    let mut dest = vec![0u8; frame.len()];
    let n = c.compress_to_buffer(data, &mut dest).unwrap();
    assert_eq!(n, frame.len());
    let frame2 = dest[..n].to_vec();
    let mut dec = Decompressor::with_dictionary(dict).unwrap();
    let out = dec.decompress(&frame2, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn compressor_compress_to_buffer_exact_size_roundtrip() {
    let data = b"compressor exact-size roundtrip";
    let mut c = Compressor::new(3).unwrap();
    let frame = c.compress(data).unwrap();
    let mut dest = vec![0u8; frame.len()];
    let n = c.compress_to_buffer(data, &mut dest).unwrap();
    assert_eq!(n, frame.len());
    let out = decompress(&dest[..n], data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn decompress_to_buffer_writes_into_exact_destination_via_direct_write() {
    let data = b"direct-write decompress roundtrip payload";
    let frame = compress(data, 3).unwrap();
    let mut dest = vec![0u8; data.len()];
    let n = zstd::bulk::decompress_to_buffer(&frame, &mut dest).unwrap();
    assert_eq!(n, data.len());
    assert_eq!(&dest[..n], data);
}

#[test]
fn decompressor_decompress_to_buffer_into_exact_destination() {
    let data = b"decompressor exact-size roundtrip";
    let frame = compress(data, 3).unwrap();
    let mut d = Decompressor::default();
    let mut dest = vec![0u8; data.len()];
    let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
    assert_eq!(n, data.len());
    assert_eq!(&dest[..n], data);
}

#[test]
fn decompressor_decompress_to_buffer_does_not_touch_slack_beyond_content() {
    let data = b"slack-destination decompress test";
    let frame = compress(data, 3).unwrap();
    let mut dest = vec![0xEEu8; data.len() + 8];
    let n = Decompressor::default()
        .decompress_to_buffer(&frame, &mut dest)
        .unwrap();
    assert_eq!(n, data.len());
    assert_eq!(&dest[..n], data);
    assert!(dest[n..].iter().all(|&b| b == 0xEE));
}
