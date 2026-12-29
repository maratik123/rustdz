//! Stream round-trip tests (Phase 3.4 subtask 3.4.3).
//!
//! Ported in spirit from the zstd-rs stream encoder behavior: write chunks,
//! finish (explicitly or via auto-finish), then decode and compare, across
//! several levels.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::cell::RefCell;
use std::io::{Read, Write};

use zstd::stream::read::Decoder;
use zstd::stream::write::Encoder;

fn decode(compressed: &[u8]) -> Vec<u8> {
    let mut d = Decoder::new(compressed);
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    out
}

fn repeat_text(n: usize) -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog; ";
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(text);
    }
    out.truncate(n);
    out
}

fn pseudo_random(seed: u64, n: usize) -> Vec<u8> {
    let mut input = vec![0u8; n];
    let mut state = seed;
    for b in &mut input {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *b = state.to_le_bytes()[0];
    }
    input
}

#[test]
fn stream_roundtrip_chunks_across_levels() {
    let input = repeat_text(200_000);
    for &level in &[1, 3, 7, 19] {
        let mut encoder = Encoder::new(Vec::new(), level).unwrap();
        let mut pos = 0;
        let mut chunk = 0;
        while pos < input.len() {
            let size = [997, 4096, 8192][chunk % 3];
            let end = (pos + size).min(input.len());
            encoder.write_all(&input[pos..end]).unwrap();
            pos = end;
            chunk += 1;
        }
        let compressed = encoder.finish().unwrap();
        assert_eq!(decode(&compressed), input, "level {level}");
    }
}

#[test]
fn stream_roundtrip_random_across_levels() {
    let input = pseudo_random(0x1234_5678_9abc_def0, 100_000);
    for &level in &[1, 3, 22] {
        let mut encoder = Encoder::new(Vec::new(), level).unwrap();
        let mut pos = 0;
        while pos < input.len() {
            let end = (pos + 4096).min(input.len());
            encoder.write_all(&input[pos..end]).unwrap();
            pos = end;
        }
        let compressed = encoder.finish().unwrap();
        assert_eq!(decode(&compressed), input, "level {level}");
    }
}

#[test]
fn stream_roundtrip_flush_midway_concatenates_frames() {
    let mut encoder = Encoder::new(Vec::new(), 3).unwrap();
    encoder.write_all(&[0x42u8; 10_000]).unwrap();
    encoder.flush().unwrap();
    encoder.write_all(&[0x99u8; 10_000]).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut expected = vec![0x42u8; 10_000];
    expected.extend(std::iter::repeat_n(0x99u8, 10_000));
    assert_eq!(decode(&compressed), expected);
}

#[test]
fn stream_auto_finish_on_drop_does_not_panic() {
    let input = repeat_text(5_000);
    let mut encoder = Encoder::new(Vec::new(), 3).unwrap().auto_finish();
    encoder.write_all(&input).unwrap();
    // Dropping the wrapper finishes the stream automatically.
}

#[test]
fn stream_on_finish_callback_receives_finished_writer() {
    let input = repeat_text(5_000);
    let captured = RefCell::new(None);
    {
        let mut encoder = Encoder::new(Vec::new(), 3).unwrap().on_finish(|result| {
            if let Ok(w) = result {
                *captured.borrow_mut() = Some(w);
            }
        });
        encoder.write_all(&input).unwrap();
    }
    let compressed = captured.borrow().clone().expect("callback ran");
    assert_eq!(decode(&compressed), input);
}

#[test]
fn stream_write_after_finish_errors() {
    let mut encoder = Encoder::new(Vec::new(), 3).unwrap();
    encoder.write_all(&[1u8; 100]).unwrap();
    encoder.do_finish().unwrap();
    assert_matches!(
        encoder.write_all(&[2u8; 10]),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput && e.to_string() == "invalid state"
    );
}

#[test]
fn stream_do_finish_is_idempotent() {
    let mut encoder = Encoder::new(Vec::new(), 3).unwrap();
    encoder.write_all(&[1u8; 100]).unwrap();
    encoder.do_finish().unwrap();
    encoder.do_finish().unwrap();
    assert_ne!(encoder.get_ref(), &[]);
}
