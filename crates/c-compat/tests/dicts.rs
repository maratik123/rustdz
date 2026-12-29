//! Dictionary registration and dict-ID selection tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;
use std::borrow::Cow;

use rustdz::Error;
use rustdz::cancel::NeverCancelled;
use rustdz::dict::DictState;
use rustdz::dict::EncoderDictionary;
use zstd_c_compat::{CCtx, DCtx, EndDirective, finalize_dictionary};

fn make_prepared(content: &[u8], dict_id: u32) -> (Vec<u8>, EncoderDictionary<'static>) {
    let samples: Vec<Vec<u8>> = vec![vec![b'x'; 10], vec![b'y'; 20]];
    let refs: Vec<&[u8]> = samples.iter().map(|v| &v[..]).collect();
    let dict_bytes = finalize_dictionary(content, &refs, 2000, dict_id, 3).unwrap();
    let prepared = EncoderDictionary::try_copy(&dict_bytes, 3).unwrap();
    (dict_bytes, prepared)
}

fn encode_with_dict(state: &DictState<'_>, data: &[u8]) -> Vec<u8> {
    let mut cc = CCtx::new(
        3,
        None,
        Some(state),
        Some(data.len() as u64),
        0,
        true,
        false,
        NeverCancelled,
    );
    let mut dst = vec![0u8; 1 << 20];
    let r = cc
        .compress_stream2(data, &mut dst, EndDirective::End)
        .unwrap();
    dst[..r.produced].to_vec()
}

fn decode_with_begin<'a>(
    dec: &mut DCtx<'a, NeverCancelled>,
    frame: &[u8],
    dict: Option<&'a DictState<'a>>,
) -> Vec<u8> {
    dec.decompress_begin(dict).unwrap();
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
    out
}

#[test]
fn raw_dict_via_begin() {
    let raw = b"abcdefgh".repeat(500);
    let data = raw.clone();
    let state = DictState::Raw(Cow::Borrowed(&raw));
    let frame = encode_with_dict(&state, &data);
    let mut dec = DCtx::new(false, None, NeverCancelled);
    assert_eq!(decode_with_begin(&mut dec, &frame, Some(&state)), data);
}

#[test]
fn duplicate_dict_id_replaces() {
    let content_a = vec![b'A'; 1000];
    let content_b = vec![b'B'; 1000];
    let (_, dict_a) = make_prepared(&content_a, 42);
    let (_, dict_b) = make_prepared(&content_b, 42);
    let state_a = DictState::Prepared(&dict_a);
    let state_b = DictState::Prepared(&dict_b);
    // Encode with B, register A then B (duplicate ID replaces).
    let frame_b = encode_with_dict(&state_b, &content_b);
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.ref_dict(Some(&state_a)).unwrap();
    dec.ref_dict(Some(&state_b)).unwrap();
    dec.decompress_begin_with_registration().unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        let written = dec
            .decompress_continue(&frame_b[pos..pos + n], &mut dst)
            .unwrap();
        pos += n;
        out.extend_from_slice(&dst[..written]);
    }
    assert_eq!(out, content_b);
}

#[test]
fn id_zero_is_real_key() {
    let raw1 = vec![b'a'; 1000];
    let raw2 = vec![b'b'; 1000];
    let state1 = DictState::Raw(Cow::Borrowed(&raw1));
    let state2 = DictState::Raw(Cow::Borrowed(&raw2));
    let frame = encode_with_dict(&state2, &raw2);
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.ref_dict(Some(&state1)).unwrap();
    dec.ref_dict(Some(&state2)).unwrap();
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
    assert_eq!(out, raw2);
}

#[test]
fn ref_multiple_dicts_selects_by_header_id() {
    let content1 = vec![b'C'; 1000];
    let content2 = vec![b'D'; 1000];
    let (_, dict1) = make_prepared(&content1, 1);
    let (_, dict2) = make_prepared(&content2, 2);
    let state1 = DictState::Prepared(&dict1);
    let state2 = DictState::Prepared(&dict2);
    let frame = encode_with_dict(&state2, &content2);
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.ref_multiple_dicts(&[&state1, &state2]).unwrap();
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
    assert_eq!(out, content2);
}

#[test]
fn ref_prefix_is_single_use() {
    let content = vec![b'E'; 1000];
    let (_, dict) = make_prepared(&content, 7);
    let state = DictState::Prepared(&dict);
    let frame = encode_with_dict(&state, &content);
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.ref_prefix(&state).unwrap();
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
    assert_eq!(out, content);
    // Prefix consumed: a second frame without re-registering fails.
    dec.decompress_begin_with_registration().unwrap();
    let mut err = None;
    let mut pos2 = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        match dec.decompress_continue(&frame[pos2..pos2 + n], &mut dst) {
            Ok(_) => pos2 += n,
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_matches!(
        err,
        Some(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}
