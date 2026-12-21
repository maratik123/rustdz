//! Golden MT fixtures: byte-exact -T1 (bulk + stream) and round-trips.
//!
//! Reads the seven committed fixtures in tests/data/mt/ (producer: the C
//! reference, nbWorkers=1). Fixture names carry the level; `window_log` 17 is
//! explicit for all fixtures except the text fixture, generated with the
//! C default (-1).

use core::num::NonZeroU8;
use std::io::Write as _;

use rustdz::bulk::{Compressor, Decompressor, decompress};
use rustdz::stream::Encoder;

const FIXTURES: &[(&str, i32, Option<u8>)] = &[
    ("mt-empty-l3-w17-t1.zst", 3, Some(17)),
    ("mt-small-l3-w17-t1.zst", 3, Some(17)),
    ("mt-single-job-l3-w17-t1.zst", 3, Some(17)),
    ("mt-multi-job-l1-w17-t1.zst", 1, Some(17)),
    ("mt-multi-job-l3-w17-t1.zst", 3, Some(17)),
    ("mt-multi-job-l19-w17-t1.zst", 19, Some(17)),
    ("mt-text-l3-2mb-t1.zst", 3, None),
];

fn fixture(name: &str) -> Vec<u8> {
    match name {
        "mt-empty-l3-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-empty-l3-w17-t1.zst"
        ))
        .to_vec(),
        "mt-small-l3-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-small-l3-w17-t1.zst"
        ))
        .to_vec(),
        "mt-single-job-l3-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-single-job-l3-w17-t1.zst"
        ))
        .to_vec(),
        "mt-multi-job-l1-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-multi-job-l1-w17-t1.zst"
        ))
        .to_vec(),
        "mt-multi-job-l3-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-multi-job-l3-w17-t1.zst"
        ))
        .to_vec(),
        "mt-multi-job-l19-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-multi-job-l19-w17-t1.zst"
        ))
        .to_vec(),
        "mt-text-l3-2mb-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/mt/mt-text-l3-2mb-t1.zst"
        ))
        .to_vec(),
        _ => panic!("unknown fixture {name}"),
    }
}

fn decompress_fixture(name: &str) -> Vec<u8> {
    let golden = fixture(name);
    let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
    decompress(&golden, capacity).unwrap()
}

fn bulk_encode_mt(data: &[u8], level: i32, window_log: Option<u8>, workers: u32) -> Vec<u8> {
    let mut c = Compressor::new(level).unwrap();
    if let Some(wl) = window_log {
        c.window_log(NonZeroU8::new(wl)).unwrap();
    }
    c.multithread(Some(workers));
    c.compress(data).unwrap()
}

fn stream_encode_mt(data: &[u8], level: i32, window_log: Option<u8>, workers: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, level).unwrap();
        if let Some(wl) = window_log {
            enc.window_log(NonZeroU8::new(wl));
        }
        enc.multithread(Some(workers));
        enc.write_all(data).unwrap();
        enc.flush().unwrap();
    }
    buf
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_byte_exact_bulk_t1() {
    for &(name, level, window_log) in FIXTURES {
        let golden = fixture(name);
        let original = decompress_fixture(name);
        let ours = bulk_encode_mt(&original, level, window_log, 1);
        assert_eq!(ours, golden, "bulk multithread(1) mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_byte_exact_stream_t1() {
    for &(name, level, window_log) in FIXTURES {
        let golden = fixture(name);
        let original = decompress_fixture(name);
        let ours = stream_encode_mt(&original, level, window_log, 1);
        assert_eq!(ours, golden, "stream multithread(1) mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_roundtrip_t1_bulk() {
    for &(name, level, window_log) in FIXTURES {
        let original = decompress_fixture(name);
        let compressed = bulk_encode_mt(&original, level, window_log, 1);
        let out = decompress(&compressed, original.len()).unwrap();
        assert_eq!(out, original, "bulk -T1 round-trip failed for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_roundtrip_t1_stream() {
    for &(name, level, window_log) in FIXTURES {
        let original = decompress_fixture(name);
        let compressed = stream_encode_mt(&original, level, window_log, 1);
        let out = decompress(&compressed, original.len()).unwrap();
        assert_eq!(out, original, "stream -T1 round-trip failed for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_roundtrip_t0() {
    for &(name, level, window_log) in FIXTURES {
        let original = decompress_fixture(name);
        let bulk = bulk_encode_mt(&original, level, window_log, 0);
        let bulk_out = decompress(&bulk, original.len()).unwrap();
        assert_eq!(bulk_out, original, "bulk -T0 round-trip failed for {name}");
        let stream = stream_encode_mt(&original, level, window_log, 0);
        let stream_out = decompress(&stream, original.len()).unwrap();
        assert_eq!(
            stream_out, original,
            "stream -T0 round-trip failed for {name}"
        );
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_decode_to_original() {
    for &(name, _, _) in FIXTURES {
        let golden = fixture(name);
        let original = decompress_fixture(name);
        let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
        let out = decompress(&golden, capacity).unwrap();
        assert_eq!(out, original, "decoder mismatch for {name}");
    }
}
