//! `DStream` buffered-feed, hint, stable-out and advisory-size tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;

use rustdz::Error;
use rustdz::cancel::NeverCancelled;
use rustdz::compress::encode_frame;
use rustdz::parameters::DParameter;
use zstd_c_compat::DStream;

fn data_pattern(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect()
}

fn feed_all(
    ds: &mut DStream<'_, NeverCancelled>,
    frame: &[u8],
    src_chunk: usize,
    dst_len: usize,
) -> Vec<u8> {
    let mut dst = vec![0u8; dst_len];
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut last = zstd_c_compat::BufferedFeed {
        consumed: 0,
        produced: 0,
        hint: 1,
        frame_complete: false,
    };
    while pos < frame.len() {
        let end = (pos + src_chunk).min(frame.len());
        last = ds.decompress_stream(&frame[pos..end], &mut dst).unwrap();
        assert_eq!(last.consumed, end - pos);
        out.extend_from_slice(&dst[..last.produced]);
        pos = end;
    }
    while !last.frame_complete {
        last = ds.decompress_stream(&[], &mut dst).unwrap();
        out.extend_from_slice(&dst[..last.produced]);
    }
    assert_eq!(last.hint, 0);
    out
}

#[test]
fn byte_by_byte_decodes() {
    let data = data_pattern(5000);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    assert_eq!(feed_all(&mut ds, &frame, 1, 16), data);
}

#[test]
fn hint_zero_only_when_complete_and_flushed() {
    let data = data_pattern(5000);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    let mut dst = vec![0u8; 64];
    let first = ds.decompress_stream(&frame[..1], &mut dst).unwrap();
    assert_ne!(first.hint, 0);
    assert!(!first.frame_complete);
    let mut pos = 1usize;
    let mut last = first;
    while pos < frame.len() {
        let end = (pos + 8).min(frame.len());
        last = ds.decompress_stream(&frame[pos..end], &mut dst).unwrap();
        if pos + 8 < frame.len() {
            assert_ne!(last.hint, 0);
            assert!(!last.frame_complete);
        }
        pos = end;
    }
    if !last.frame_complete {
        while !last.frame_complete {
            last = ds.decompress_stream(&[], &mut dst).unwrap();
        }
    }
    assert!(last.frame_complete);
    assert_eq!(last.hint, 0);
}

#[test]
fn hint_one_when_unflushed() {
    let data = data_pattern(5000);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    let mut tiny = vec![0u8; 1];
    let r = ds.decompress_stream(&frame, &mut tiny).unwrap();
    assert_eq!(r.produced, 1);
    assert_eq!(r.hint, 1);
    assert!(!r.frame_complete);
    let mut big = vec![0u8; 8192];
    let r2 = ds.decompress_stream(&[], &mut big).unwrap();
    assert_eq!(r2.hint, 0);
    assert!(r2.frame_complete);
    let mut total = vec![tiny[0]];
    total.extend_from_slice(&big[..r2.produced]);
    assert_eq!(total, data);
}

#[test]
fn stable_out_violation_rejected_same_dst_decodes() {
    let data = data_pattern(5000);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut ds = DStream::new(false, None, true, NeverCancelled);
    let mut dst_a = vec![0u8; 16];
    ds.decompress_stream(&frame[..1], &mut dst_a).unwrap();
    let mut dst_b = vec![0u8; 16];
    assert_matches!(
        ds.decompress_stream(&frame[1..2], &mut dst_b),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: stable output buffer changed"
    );
    let mut out = Vec::new();
    for byte in &frame[1..] {
        let r = ds
            .decompress_stream(std::slice::from_ref(byte), &mut dst_a)
            .unwrap();
        out.extend_from_slice(&dst_a[..r.produced]);
    }
    let mut last = ds.decompress_stream(&[], &mut dst_a).unwrap();
    out.extend_from_slice(&dst_a[..last.produced]);
    while !last.frame_complete {
        last = ds.decompress_stream(&[], &mut dst_a).unwrap();
        out.extend_from_slice(&dst_a[..last.produced]);
    }
    assert_eq!(out, data);
}

#[test]
fn multi_frame_stream() {
    let data1 = data_pattern(5000);
    let data2 = data_pattern(3000);
    let frame1 = encode_frame(&data1, false, 3).unwrap();
    let frame2 = encode_frame(&data2, false, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    assert_eq!(feed_all(&mut ds, &frame1, 7, 32), data1);
    assert_eq!(feed_all(&mut ds, &frame2, 5, 32), data2);
}

#[test]
fn reset_parameters_clears_then_reset_restores() {
    let data = data_pattern(200);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    ds.set_parameter(DParameter::MaxBlockSize(1024)).unwrap();
    assert_eq!(ds.get_parameter(DParameter::MaxBlockSize(0)).unwrap(), 1024);
    assert_eq!(feed_all(&mut ds, &frame, 7, 32), data);
    ds.reset();
    assert_eq!(ds.get_parameter(DParameter::MaxBlockSize(0)).unwrap(), 1024);
}

#[test]
fn advisory_sizes() {
    assert_eq!(zstd_c_compat::dstream_in_size(), 131_072 + 3);
    assert_eq!(zstd_c_compat::dstream_out_size(), 131_072);
    assert_eq!(
        DStream::<'static, NeverCancelled>::dstream_in_size(),
        131_075
    );
    assert_eq!(
        DStream::<'static, NeverCancelled>::dstream_out_size(),
        131_072
    );
    assert_eq!(zstd_c_compat::cstream_in_size(), 131_072);
    assert_eq!(zstd_c_compat::cstream_out_size(), 131_591);
}
