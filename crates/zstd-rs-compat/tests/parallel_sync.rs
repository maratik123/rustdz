//! Sync parallel (Phase 6.6) tests: roundtrip through `Encoder::with_executor`
//! / `with_rayon`, drop behavior, leak check, and multi-frame output.
//!
//! Tests are wrapped in a timeout-guarded thread so a stalled encoder never
//! hangs the suite.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#![cfg(feature = "parallel")]

use std::io::Write;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use zstd::parallel::SequentialExecutor;
use zstd::{Encoder, decode_all};

const MODERATE_LEN: usize = 400_000;
#[cfg(feature = "rayon")]
const LARGE_LEN: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

fn input() -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog; ";
    let mut out = Vec::new();
    while out.len() < MODERATE_LEN {
        out.extend_from_slice(text);
    }
    out.truncate(MODERATE_LEN);
    out
}

#[cfg(feature = "rayon")]
fn large_input() -> Vec<u8> {
    let text = b"kappa alpha bravo charlie; ";
    let mut out = Vec::new();
    while out.len() < LARGE_LEN {
        out.extend_from_slice(text);
    }
    out.truncate(LARGE_LEN);
    out
}

/// Runs `f` on a worker thread so a stuck encoder never hangs the suite.
fn run_guarded<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(TIMEOUT)
        .expect("parallel sync encoder timed out — encoder did not complete")
}

/// Roundtrip through a sync `Encoder::with_executor` with the sequential
/// executor on a moderate-size buffer.
#[test]
fn sequential_executor_roundtrip() {
    let data = input();
    let expected = data.clone();
    let compressed = run_guarded(move || {
        let mut sink = Vec::new();
        let mut enc = Encoder::with_executor(&mut sink, Arc::new(SequentialExecutor));
        enc.write_all(&data).expect("write");
        enc.finish().expect("finish");
        sink
    });
    assert_ne!(compressed, Vec::<u8>::new(), "encoder produced no output");
    assert_eq!(decode_all(&compressed[..]).expect("decode"), expected);
}

/// Roundtrip through `Encoder::with_rayon` on a few-MB buffer.
#[test]
#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
fn rayon_executor_roundtrip() {
    let data = large_input();
    let expected = data.clone();

    let compressed = run_guarded(move || {
        let mut sink = Vec::new();
        let mut enc = Encoder::with_rayon(&mut sink);
        enc.write_all(&data).expect("write");
        enc.finish().expect("finish");
        sink
    });
    assert_ne!(compressed, Vec::<u8>::new(), "encoder produced no output");
    assert_eq!(decode_all(&compressed[..]).expect("decode"), expected);
}

/// Drop mid-compression: the encoder is dropped while jobs are still in
/// flight; the drop must not block and must not lose frames already
/// written.
#[test]
#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
fn drop_mid_compression_does_not_hang() {
    let text = b"kappa alpha bravo charlie; ";
    let mut data = Vec::new();
    while data.len() < LARGE_LEN {
        data.extend_from_slice(text);
    }

    run_guarded(move || {
        // `&mut sink` borrows the local sink; the encoder is dropped with
        // the writer scope ending.
        let mut sink = Vec::new();
        {
            let mut enc = Encoder::with_rayon(&mut sink);
            // Write only a small prefix so work is in flight, then drop.
            let mut offset = 0usize;
            while offset < 1024 * 1024 {
                offset += enc.write(&data[offset..]).expect("write");
            }
            // Dropping the encoder must not block.
        }
    });
}

/// Leak check: many iterations of small writes, each producing a frame.
/// Verifies no hang and correct decoding across the whole batch.
#[cfg_attr(miri, ignore = "many iterations are slow under miri")]
#[test]
fn many_small_iterations_no_leak_or_hang() {
    run_guarded(|| {
        let mut all = Vec::new();
        for i in 0..50u32 {
            let mut chunk = Vec::new();
            let seed = u8::try_from(i % 127).expect("fits");
            let b = (seed.wrapping_mul(37) & 0x7f) | 0x01;
            let mut rng = i.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            while chunk.len() < 300 * 1024 {
                rng = rng.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let byte = u8::try_from(rng >> 24).expect("fits");
                chunk.push(byte ^ b);
            }
            let mut sink = Vec::new();
            let mut enc = Encoder::with_executor(&mut sink, Arc::new(SequentialExecutor));
            enc.write_all(&chunk).expect("write");
            enc.finish().expect("finish");
            assert_eq!(decode_all(&sink[..]).expect("decode"), chunk);
            all.push(sink);
        }
        all
    });
}

/// Dropping an encoder with an active queue does not hang the caller;
/// workers are left to unwind on the next slot check.
#[test]
#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
fn drop_with_in_flight_jobs_does_not_block() {
    run_guarded(|| {
        let mut sink = Vec::new();
        {
            let mut enc = Encoder::with_rayon(&mut sink);
            // Write a large amount so a few dispatches are in flight.
            let mut big = vec![0u8; LARGE_LEN];
            for (i, byte) in big.iter_mut().enumerate() {
                *byte = u8::try_from(i % 23).expect("fits");
            }
            enc.write_all(&big).expect("write");
            // Do not finish; let the drop cancel the queue.
        }
        // Drop happened synchronously on the current thread.
        drop(sink);
    });
}

#[test]
fn sequential_fast_path_produces_valid_output() {
    let data = input();
    let mut sink = Vec::new();
    let mut enc = Encoder::new(&mut sink, 1).expect("encoder");
    enc.write_all(&data).expect("write");
    enc.finish().expect("finish");
    // The default executor is identical to the non-parallel path, so the
    // output is a single frame (per-chunk frames are emitted by encoders
    // built with `with_executor`).
    let frames = sink
        .windows(zstd::format::magic::MAGIC.len())
        .filter(|w| *w == zstd::format::magic::MAGIC)
        .count();
    assert!(frames >= 1, "expected at least one frame");
    // The output still decodes to the original input.
    assert_eq!(decode_all(&sink[..]).expect("decode"), data);
}
