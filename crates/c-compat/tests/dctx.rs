//! `DCtx` exact-feed, poison, stable-out and parameter tests.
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
use zstd_c_compat::{DCtx, Stage};

fn data_pattern(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect()
}

fn decode_exact(frame: &[u8]) -> Vec<u8> {
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        let written = dec
            .decompress_continue(&frame[pos..pos + n], &mut dst)
            .unwrap();
        pos += n;
        out.extend_from_slice(&dst[..written]);
    }
    assert_eq!(pos, frame.len());
    assert_eq!(dec.stage(), Stage::FrameComplete);
    out
}

#[test]
fn exact_feed_chunked_decodes() {
    let data = data_pattern(5000);
    let frame = encode_frame(&data, false, 3).unwrap();
    assert_eq!(decode_exact(&frame), data);
}

#[test]
fn raw_partial_feed_only() {
    let data = b"ababa".to_vec();
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    let mut dst = vec![0u8; 16];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        let is_raw_stage = matches!(
            dec.stage(),
            Stage::DecompressBlock | Stage::DecompressLastBlock
        );
        // Raw blocks accept a partial feed; split only the raw block chunk.
        let feed_n = if is_raw_stage && n > 2 { 2 } else { n };
        let written = dec
            .decompress_continue(&frame[pos..pos + feed_n], &mut dst)
            .unwrap();
        pos += feed_n;
        out.extend_from_slice(&dst[..written]);
        if feed_n < n {
            assert_eq!(dec.next_src_size(), n - feed_n);
        }
    }
    assert_eq!(out, data);
}

#[test]
fn wrong_src_len_is_error_and_state_preserved() {
    let data = data_pattern(100);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    assert_eq!(dec.next_src_size(), 5);
    assert_matches!(
        dec.decompress_continue(&frame[..4], &mut [0u8; 16]),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: srcSize wrong"
    );
    // State preserved: the correct feed still works.
    let mut dst = vec![0u8; 16];
    assert_eq!(dec.decompress_continue(&frame[..5], &mut dst).unwrap(), 0);
}

#[test]
fn checksum_mismatch_poisons() {
    let data = data_pattern(100);
    let mut frame = encode_frame(&data, true, 3).unwrap();
    let last = frame.len() - 1;
    frame[last] ^= 0xFF;
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut pos = 0usize;
    let mut err = None;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        match dec.decompress_continue(&frame[pos..pos + n], &mut dst) {
            Ok(_) => pos += n,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_matches!(
        err,
        Some(e) if matches!(e, Error::ChecksumMismatch) && e.to_string() == "checksum mismatch"
    );
    // Poisoned: subsequent calls fail.
    assert_matches!(
        dec.decompress_continue(&[], &mut dst),
        Err(Error::InvalidState)
    );
}

#[test]
fn dst_too_small_poisons() {
    let data = b"hello world".to_vec();
    let frame = encode_frame(&data, false, 3).unwrap();
    // Feed header chunks with position tracking, then a too-small dst for the raw block.
    let mut dec2 = DCtx::new(false, None, NeverCancelled);
    dec2.decompress_begin(None).unwrap();
    let mut pos = 0usize;
    let mut tiny = vec![0u8; 1];
    while dec2.next_src_size() > 0 {
        let n = dec2.next_src_size();
        let r = dec2.decompress_continue(&frame[pos..pos + n], &mut tiny);
        pos += n;
        if n == 11 {
            assert_matches!(
                r,
                Err(e) if matches!(e, Error::DestinationTooSmall)
                    && e.to_string() == "destination buffer is too small"
            );
            break;
        }
        r.unwrap();
    }
    assert_matches!(
        dec2.decompress_continue(&[], &mut tiny),
        Err(Error::InvalidState)
    );
}

#[test]
fn stable_out_violation_rejected_same_dst_decodes() {
    let data = data_pattern(100);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    assert_eq!(
        dec.set_parameter(DParameter::StableOutBuffer(true))
            .unwrap(),
        1
    );
    assert_eq!(
        dec.get_parameter(DParameter::StableOutBuffer(false))
            .unwrap(),
        1
    );
    dec.decompress_begin(None).unwrap();
    let mut dst_a = vec![0u8; 200_000];
    let n = dec.next_src_size();
    dec.decompress_continue(&frame[..n], &mut dst_a).unwrap();
    let mut dst_b = vec![0u8; 200_000];
    assert_matches!(
        dec.decompress_continue(&frame[n..n + dec.next_src_size()], &mut dst_b),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: stable output buffer changed"
    );
    // Same dst resumes and decodes fully.
    let mut pos = n;
    let mut out = Vec::new();
    while dec.next_src_size() > 0 {
        let m = dec.next_src_size();
        let written = dec
            .decompress_continue(&frame[pos..pos + m], &mut dst_a)
            .unwrap();
        pos += m;
        out.extend_from_slice(&dst_a[..written]);
    }
    assert_eq!(out, data);
}

#[test]
fn reset_clears_stable_out_memory() {
    let data = data_pattern(100);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.set_parameter(DParameter::StableOutBuffer(true))
        .unwrap();
    dec.decompress_begin(None).unwrap();
    let mut dst_a = vec![0u8; 200_000];
    let n = dec.next_src_size();
    dec.decompress_continue(&frame[..n], &mut dst_a).unwrap();
    dec.reset();
    dec.decompress_begin(None).unwrap();
    let mut dst_b = vec![0u8; 200_000];
    // New first dst after reset is accepted.
    assert_eq!(dec.decompress_continue(&frame[..n], &mut dst_b).unwrap(), 0);
}

#[test]
fn set_get_max_block_size() {
    let mut dec = DCtx::new(false, None, NeverCancelled);
    assert_eq!(
        dec.set_parameter(DParameter::MaxBlockSize(1024)).unwrap(),
        1024
    );
    assert_eq!(
        dec.get_parameter(DParameter::MaxBlockSize(0)).unwrap(),
        1024
    );
    assert_matches!(
        dec.set_parameter(DParameter::MaxBlockSize(512)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: max block size out of bounds"
    );
    assert_eq!(
        dec.get_parameter(DParameter::MaxBlockSize(512)).unwrap(),
        1024
    );
}

#[test]
fn decompress_begin_with_registration_decodes() {
    let data = data_pattern(200);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin_with_registration().unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        let written = dec
            .decompress_continue(&frame[pos..pos + n], &mut dst)
            .unwrap();
        pos += n;
        out.extend_from_slice(&dst[..written]);
    }
    assert_eq!(out, data);
}

#[test]
fn sizeof_dctx_grows_with_workspace() {
    let before = DCtx::new(false, None, NeverCancelled).sizeof_dctx();
    let data = data_pattern(1000);
    let frame = encode_frame(&data, false, 3).unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut dec2 = DCtx::new(false, None, NeverCancelled);
    dec2.decompress_begin(None).unwrap();
    let mut pos = 0usize;
    while dec2.next_src_size() > 0 {
        let n = dec2.next_src_size();
        dec2.decompress_continue(&frame[pos..pos + n], &mut dst)
            .unwrap();
        pos += n;
    }
    assert!(dec2.sizeof_dctx() >= before);
    assert!(before > 0);
}
