//! Golden-style self-checks for parameter parity (Phase 9.1).
//!
//! Deterministic self-checks only: no fixtures regenerated; compare explicit-parameter
//! runs against the default and between repeated runs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::Write as _;

use zstd::bulk::{Compressor, decompress};
use zstd::parameters::CParameter;
use zstd::stream::Encoder;
use zstd::stream::EncoderParamsView;

fn sample_data() -> Vec<u8> {
    // ~48 KiB deterministic pseudo-random payload (no external fixture).
    let mut buf = Vec::with_capacity(48 * 1024);
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    while buf.len() < 48 * 1024 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        buf.extend_from_slice(&state.to_le_bytes());
    }
    buf
}

fn with_params(params: &[CParameter]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        for p in params {
            enc.set_parameter(*p).unwrap();
        }
        enc.write_all(&sample_data()).unwrap();
        enc.flush().unwrap();
    }
    buf
}

#[test]
fn explicit_hash_chain_search_minmatch_targetlength_roundtrip_and_deterministic() {
    let data = sample_data();
    let params = [
        CParameter::HashLog(20),
        CParameter::ChainLog(18),
        CParameter::SearchLog(5),
        CParameter::MinMatch(5),
        CParameter::TargetLength(16),
    ];

    let mut c = Compressor::new(3).unwrap();
    for p in params {
        c.set_parameter(p).unwrap();
    }
    let bulk = c.compress(&data).unwrap();
    let out = decompress(&bulk, data.len()).unwrap();
    assert_eq!(out, data, "bulk round-trip mismatch");

    let bulk_repeat = {
        let mut c = Compressor::new(3).unwrap();
        for p in params {
            c.set_parameter(p).unwrap();
        }
        c.compress(&data).unwrap()
    };
    assert_eq!(
        bulk, bulk_repeat,
        "bulk explicit-params run is not deterministic"
    );

    let stream = with_params(&params);
    let decoded = decompress(&stream, data.len()).unwrap();
    assert_eq!(decoded, data, "stream round-trip mismatch");

    let stream_repeat = with_params(&params);
    assert_eq!(
        stream, stream_repeat,
        "stream explicit-params run is not deterministic"
    );
}

#[test]
fn mt_job_size_overlap_log_deterministic_across_runs() {
    let data = sample_data();
    let params = [CParameter::JobSize(1024), CParameter::OverlapSizeLog(2)];

    let mut c = Compressor::new(3).unwrap();
    for p in params {
        c.set_parameter(p).unwrap();
    }
    c.multithread(Some(2));
    let a = c.compress(&data).unwrap();
    let out = decompress(&a, data.len()).unwrap();
    assert_eq!(out, data, "MT round-trip mismatch");

    let mut c = Compressor::new(3).unwrap();
    for p in params {
        c.set_parameter(p).unwrap();
    }
    c.multithread(Some(2));
    let b = c.compress(&data).unwrap();
    assert_eq!(
        a, b,
        "MT explicit JobSize/OverlapSizeLog run is not deterministic"
    );

    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        for p in params {
            enc.set_parameter(p).unwrap();
        }
        enc.multithread(Some(2));
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let stream_a = buf;
    let decoded = decompress(&stream_a, data.len()).unwrap();
    assert_eq!(decoded, data, "MT stream round-trip mismatch");

    let mut buf2 = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf2, 3).unwrap();
        for p in params {
            enc.set_parameter(p).unwrap();
        }
        enc.multithread(Some(2));
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    assert_eq!(
        stream_a, buf2,
        "MT stream explicit JobSize/OverlapSizeLog run is not deterministic"
    );
}

#[test]
fn single_thread_job_size_overlap_log_are_ignored() {
    let data = sample_data();

    let mut c_default = Compressor::new(3).unwrap();
    let default_bulk = c_default.compress(&data).unwrap();
    let mut c_params = Compressor::new(3).unwrap();
    c_params.set_parameter(CParameter::JobSize(1024)).unwrap();
    c_params
        .set_parameter(CParameter::OverlapSizeLog(2))
        .unwrap();
    let explicit_bulk = c_params.compress(&data).unwrap();
    assert_eq!(
        explicit_bulk, default_bulk,
        "single-thread bulk must ignore JobSize/OverlapSizeLog"
    );

    let default_stream = with_params(&[]);
    let explicit_stream = with_params(&[CParameter::JobSize(1024), CParameter::OverlapSizeLog(2)]);
    assert_eq!(
        explicit_stream, default_stream,
        "single-thread stream must ignore JobSize/OverlapSizeLog"
    );
}
