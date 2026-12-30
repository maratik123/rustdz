//! Golden MT fixtures: byte-exact -T1 (bulk + stream) and round-trips.
//!
//! Reads the seven committed fixtures in tests/data/mt/ (producer: the C
//! reference, nbWorkers=1). Fixture names carry the level; `window_log` 17 is
//! explicit for all fixtures except the text fixture, generated with the
//! C default (-1).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::Write as _;
use std::num::NonZeroU8;

use zstd::bulk::{Compressor, Decompressor, decompress};
use zstd::stream::Encoder;

const FIXTURES: &[(&str, i32, Option<u8>)] = &[
    ("mt-empty-l3-w17-t1.zst", 3, Some(17)),
    ("mt-small-l3-w17-t1.zst", 3, Some(17)),
    ("mt-single-job-l3-w17-t1.zst", 3, Some(17)),
    ("mt-multi-job-l1-w17-t1.zst", 1, Some(17)),
    ("mt-multi-job-l3-w17-t1.zst", 3, Some(17)),
    ("mt-multi-job-l19-w17-t1.zst", 19, Some(17)),
    ("mt-text-l3-2mb-t1.zst", 3, None),
];

fn fixture_first(name: &str) -> Option<Vec<u8>> {
    match name {
        "mt-empty-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-empty-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-small-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-small-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-single-job-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-single-job-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-l1-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-l1-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-l19-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-l19-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-text-l3-2mb-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-text-l3-2mb-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-dict-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-dict-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-empty-magicless-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-empty-magicless-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-empty-with-checksum-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-empty-with-checksum-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-magicless-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-magicless-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-with-checksum-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-with-checksum-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        _ => None,
    }
}

fn fixture_second(name: &str) -> Option<Vec<u8>> {
    match name {
        "mt-multi-job-strategy-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-strategy-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-targetcblock-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-targetcblock-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-single-thread-targetcblock-l3-w17-t0.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-single-thread-targetcblock-l3-w17-t0.zst"
            ))
            .to_vec(),
        ),
        "mt-single-thread-targetcblock-empty-l3-w17-t0.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-single-thread-targetcblock-empty-l3-w17-t0.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-greedy.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-greedy.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-lazy.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-lazy2.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy2.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-btlazy2.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-btlazy2.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-greedy-row.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-greedy-row.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-lazy-row.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy-row.zst"
            ))
            .to_vec(),
        ),
        "mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst" => Some(
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst"
            ))
            .to_vec(),
        ),
        _ => None,
    }
}

fn fixture(name: &str) -> Vec<u8> {
    fixture_first(name)
        .or_else(|| fixture_second(name))
        .unwrap_or_else(|| panic!("unknown fixture {name}"))
}

fn decompress_fixture(name: &str) -> Vec<u8> {
    let golden = fixture(name);
    let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
    decompress(&golden, capacity).unwrap()
}

fn dict_bytes(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/mt")
        .join(name)
        .with_extension("zst.dict");
    // fixture names end with .zst; the dict file is named `<fixture>.dict`.
    let _ = path;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/mt")
        .join(format!("{name}.dict"));
    std::fs::read(path).unwrap()
}

fn bulk_encode_mt_with_dict(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
    dict: &[u8],
) -> Vec<u8> {
    let mut c = Compressor::with_dictionary(level, dict).unwrap();
    if let Some(wl) = window_log {
        c.window_log(NonZeroU8::new(wl)).unwrap();
    }
    c.multithread(Some(workers));
    c.compress(data).unwrap()
}

fn stream_encode_mt_with_dict(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
    dict: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_dictionary(&mut buf, level, dict).unwrap();
        if let Some(wl) = window_log {
            enc.window_log(NonZeroU8::new(wl));
        }
        enc.multithread(Some(workers));
        enc.write_all(data).unwrap();
        enc.flush().unwrap();
    }
    buf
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

/// Every committed MT fixture (24 `.zst` files) must decode.
/// The dict fixture is decoded with its committed `.dict`; all others
/// (including magicless and checksum variants) decode without a dictionary.
/// Expected lengths are the input sizes used by the generator (see
/// tests/data/scripts/generate-mt.sh).
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn all_mt_fixtures_decode() {
    const ALL: &[(&str, usize, bool)] = &[
        ("mt-empty-l3-w17-t1.zst", 0, false),
        ("mt-empty-magicless-l3-w17-t1.zst", 0, false),
        ("mt-empty-with-checksum-l3-w17-t1.zst", 0, false),
        ("mt-multi-job-dict-l3-w17-t1.zst", 1536 * 1024, true),
        ("mt-multi-job-l1-w17-t1.zst", 1536 * 1024, false),
        ("mt-multi-job-l19-w17-t1.zst", 1536 * 1024, false),
        ("mt-multi-job-l3-w17-t1.zst", 1536 * 1024, false),
        ("mt-multi-job-ldm-l3-w17-t1-btlazy2.zst", 1536 * 1024, false),
        (
            "mt-multi-job-ldm-l3-w17-t1-greedy-row.zst",
            1536 * 1024,
            false,
        ),
        ("mt-multi-job-ldm-l3-w17-t1-greedy.zst", 1536 * 1024, false),
        (
            "mt-multi-job-ldm-l3-w17-t1-lazy-row.zst",
            1536 * 1024,
            false,
        ),
        ("mt-multi-job-ldm-l3-w17-t1-lazy.zst", 1536 * 1024, false),
        (
            "mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst",
            1536 * 1024,
            false,
        ),
        ("mt-multi-job-ldm-l3-w17-t1-lazy2.zst", 1536 * 1024, false),
        ("mt-multi-job-ldm-l3-w17-t1.zst", 1536 * 1024, false),
        ("mt-multi-job-magicless-l3-w17-t1.zst", 1536 * 1024, false),
        ("mt-multi-job-strategy-l3-w17-t1.zst", 1536 * 1024, false),
        (
            "mt-multi-job-targetcblock-l3-w17-t1.zst",
            1536 * 1024,
            false,
        ),
        (
            "mt-multi-job-with-checksum-l3-w17-t1.zst",
            1536 * 1024,
            false,
        ),
        ("mt-single-job-l3-w17-t1.zst", 512 * 1024, false),
        (
            "mt-single-thread-targetcblock-empty-l3-w17-t0.zst",
            0,
            false,
        ),
        (
            "mt-single-thread-targetcblock-l3-w17-t0.zst",
            1536 * 1024,
            false,
        ),
        ("mt-small-l3-w17-t1.zst", 100 * 1024, false),
        ("mt-text-l3-2mb-t1.zst", 2 * 1024 * 1024, false),
    ];
    assert_eq!(ALL.len(), 24, "all 24 MT fixtures must be listed");
    for &(name, expected_len, with_dict) in ALL {
        let golden = fixture(name);
        let out = if with_dict {
            let dict = dict_bytes(name);
            let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
            Decompressor::with_dictionary(&dict)
                .unwrap()
                .decompress(&golden, capacity)
                .unwrap()
        } else {
            let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
            decompress(&golden, capacity).unwrap()
        };
        assert_eq!(out.len(), expected_len, "decode length mismatch for {name}");
    }
}

#[test]
fn multithread_accepts_checksum() {
    let data = b"payload for the MT checksum check";
    let mut c = Compressor::new(3).unwrap();
    c.include_checksum(true);
    c.multithread(Some(1));
    let out = c.compress(data).unwrap();
    // header checksum flag set + tail verifies
    assert!(zstd::format::checksum::checksum_flag(out[4]));
    let expected = zstd::format::checksum::checksum(data);
    let tail = &out[out.len() - 4..];
    assert_eq!(
        zstd::format::checksum::parse_checksum(tail).unwrap(),
        expected
    );
}

#[test]
fn multithread_accepts_magicless() {
    let data = b"payload for the MT magicless check";
    let mut c = Compressor::new(3).unwrap();
    c.include_magicbytes(false);
    c.multithread(Some(1));
    let out = c.compress(data).unwrap();
    // no magic prefix
    assert!(!out.starts_with(&zstd::format::magic::MAGIC));
    // round-trips
    let expected = decompress(&out, data.len()).unwrap();
    assert_eq!(expected, data);
}

#[test]
fn multithread_accepts_enable_ldm() {
    let data: Vec<u8> = (0u32..700 * 1024)
        .map(|i| u8::try_from(i % 251 + 1).unwrap_or(0))
        .collect();
    let mut c = Compressor::new(3).unwrap();
    c.long_distance_matching(true);
    c.multithread(Some(1));
    let out = c.compress(&data).unwrap();
    let expected = decompress(&out, data.len()).unwrap();
    assert_eq!(expected, data);
}

#[test]
fn multithread_accepts_target_cblock_size() {
    let data = b"payload for the MT target-cblock check";
    let mut c = Compressor::new(3).unwrap();
    c.set_target_cblock_size(Some(std::num::NonZeroU32::new(1024).unwrap()));
    c.multithread(Some(1));
    let out = c.compress(data).unwrap();
    assert_eq!(decompress(&out, data.len()).unwrap(), data);
}

#[test]
fn multithread_accepts_strategy_override() {
    let data = b"payload for the MT strategy check";
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(zstd::parameters::CParameter::Strategy(
        zstd::parameters::Strategy::BtUltra2,
    ))
    .unwrap();
    c.multithread(Some(1));
    let out = c.compress(data).unwrap();
    assert_eq!(decompress(&out, data.len()).unwrap(), data);
}

#[test]
fn multithread_accepts_pledged_size() {
    let data = b"payload for the MT pledged-size check";
    let mut c = Compressor::new(3).unwrap();
    c.set_pledged_src_size(Some(data.len() as u64));
    c.multithread(Some(1));
    let out = c.compress(data).unwrap();
    assert_eq!(decompress(&out, data.len()).unwrap(), data);
}

#[test]
fn multithread_dictionary_roundtrips_bulk() {
    let dict = b"some dictionary";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    c.multithread(Some(1));
    let out = c
        .compress(b"payload for the MT dictionary roundtrip")
        .unwrap();
    let capacity = Decompressor::upper_bound(&out).unwrap_or(usize::MAX);
    let decoded = Decompressor::with_dictionary(dict)
        .unwrap()
        .decompress(&out, capacity)
        .unwrap();
    assert_eq!(decoded, b"payload for the MT dictionary roundtrip");
}

#[test]
fn multithread_dictionary_roundtrips_stream() {
    let dict = b"some stream dictionary";
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
        enc.multithread(Some(1));
        enc.write_all(b"payload for the MT dictionary roundtrip")
            .unwrap();
        enc.flush().unwrap();
    }
    let capacity = Decompressor::upper_bound(&buf).unwrap_or(usize::MAX);
    let decoded = Decompressor::with_dictionary(dict)
        .unwrap()
        .decompress(&buf, capacity)
        .unwrap();
    assert_eq!(decoded, b"payload for the MT dictionary roundtrip");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multithread_dictionary_fixture_byte_exact_bulk_t1() {
    let golden = fixture("mt-multi-job-dict-l3-w17-t1.zst");
    let original = decompress_fixture("mt-multi-job-dict-l3-w17-t1.zst");
    let dict = dict_bytes("mt-multi-job-dict-l3-w17-t1.zst");
    let ours = bulk_encode_mt_with_dict(&original, 3, Some(17), 1, &dict);
    assert_eq!(ours, golden, "bulk multithread(1) dictionary mismatch");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multithread_dictionary_fixture_byte_exact_stream_t1() {
    let golden = fixture("mt-multi-job-dict-l3-w17-t1.zst");
    let original = decompress_fixture("mt-multi-job-dict-l3-w17-t1.zst");
    let dict = dict_bytes("mt-multi-job-dict-l3-w17-t1.zst");
    let ours = stream_encode_mt_with_dict(&original, 3, Some(17), 1, &dict);
    assert_eq!(ours, golden, "stream multithread(1) dictionary mismatch");
}

// ---- Parallel vs sequential dispatch (rayon) ----

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in FIXTURES {
        let original = decompress_fixture(name);
        if original.len() <= 512 * 1024 {
            continue; // single-job path — identical by construction
        }
        let seq = bulk_encode_mt(&original, level, window_log, 1);
        let par = bulk_encode_mt(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixtures_parallel_dispatch_matches_sequential_stream() {
    for &(name, level, window_log) in FIXTURES {
        let original = decompress_fixture(name);
        if original.len() <= 512 * 1024 {
            continue; // single-job path — identical by construction
        }
        let seq = stream_encode_mt(&original, level, window_log, 1);
        let par = stream_encode_mt(&original, level, window_log, 4);
        assert_eq!(
            seq, par,
            "parallel vs sequential stream mismatch for {name}"
        );
    }
}

const LDM_FIXTURE: &[(&str, i32, Option<u8>)] = &[("mt-multi-job-ldm-l3-w17-t1.zst", 3, Some(17))];
const LDM_GREEDY_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-greedy.zst", 3, Some(17))];
const LDM_LAZY_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-lazy.zst", 3, Some(17))];
const LDM_LAZY2_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-lazy2.zst", 3, Some(17))];
const LDM_BTLAZY2_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-btlazy2.zst", 3, Some(17))];
const LDM_GREEDY_ROW_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-greedy-row.zst", 3, Some(17))];
const LDM_LAZY_ROW_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-lazy-row.zst", 3, Some(17))];
const LDM_LAZY2_ROW_FIXTURE: &[(&str, i32, Option<u8>)] =
    &[("mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst", 3, Some(17))];

fn fixture_ldm(name: &str) -> Vec<u8> {
    match name {
        "mt-multi-job-ldm-l3-w17-t1.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-greedy.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-greedy.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-lazy.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-lazy2.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy2.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-btlazy2.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-btlazy2.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-greedy-row.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-greedy-row.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-lazy-row.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy-row.zst"
        ))
        .to_vec(),
        "mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst" => include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/data/mt/mt-multi-job-ldm-l3-w17-t1-lazy2-row.zst"
        ))
        .to_vec(),
        _ => panic!("unknown fixture {name}"),
    }
}

fn bulk_encode_mt_ldm(data: &[u8], level: i32, window_log: Option<u8>, workers: u32) -> Vec<u8> {
    let mut c = Compressor::new(level).unwrap();
    if let Some(wl) = window_log {
        c.window_log(NonZeroU8::new(wl)).unwrap();
    }
    c.long_distance_matching(true);
    c.multithread(Some(workers));
    c.compress(data).unwrap()
}

fn bulk_encode_mt_ldm_strategy(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
    strategy: zstd::parameters::Strategy,
) -> Vec<u8> {
    let mut c = Compressor::new(level).unwrap();
    if let Some(wl) = window_log {
        c.window_log(NonZeroU8::new(wl)).unwrap();
    }
    c.set_parameter(zstd::parameters::CParameter::Strategy(strategy))
        .unwrap();
    c.long_distance_matching(true);
    c.multithread(Some(workers));
    c.compress(data).unwrap()
}

fn bulk_encode_mt_ldm_greedy(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
) -> Vec<u8> {
    bulk_encode_mt_ldm_strategy(
        data,
        level,
        window_log,
        workers,
        zstd::parameters::Strategy::Greedy,
    )
}

fn bulk_encode_mt_ldm_lazy(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
) -> Vec<u8> {
    bulk_encode_mt_ldm_strategy(
        data,
        level,
        window_log,
        workers,
        zstd::parameters::Strategy::Lazy,
    )
}

fn bulk_encode_mt_ldm_lazy2(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
) -> Vec<u8> {
    bulk_encode_mt_ldm_strategy(
        data,
        level,
        window_log,
        workers,
        zstd::parameters::Strategy::Lazy2,
    )
}

fn bulk_encode_mt_ldm_btlazy2(
    data: &[u8],
    level: i32,
    window_log: Option<u8>,
    workers: u32,
) -> Vec<u8> {
    bulk_encode_mt_ldm_strategy(
        data,
        level,
        window_log,
        workers,
        zstd::parameters::Strategy::BtLazy2,
    )
}

fn stream_encode_mt_ldm(data: &[u8], level: i32, window_log: Option<u8>, workers: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, level).unwrap();
        if let Some(wl) = window_log {
            enc.window_log(NonZeroU8::new(wl));
        }
        enc.long_distance_matching(true);
        enc.multithread(Some(workers));
        enc.write_all(data).unwrap();
        enc.flush().unwrap();
    }
    buf
}

fn decompress_ldm_fixture(name: &str) -> Vec<u8> {
    let golden = fixture_ldm(name);
    let capacity = Decompressor::upper_bound(&golden).unwrap_or(usize::MAX);
    decompress(&golden, capacity).unwrap()
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm(&original, level, window_log, 1);
        assert_eq!(ours, golden, "bulk multithread(1) LDM mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_fixture_byte_exact_stream_t1() {
    for &(name, level, window_log) in LDM_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = stream_encode_mt_ldm(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "stream multithread(1) LDM mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_fixture_parallel_dispatch_matches_sequential_stream() {
    for &(name, level, window_log) in LDM_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = stream_encode_mt_ldm(&original, level, window_log, 1);
        let par = stream_encode_mt_ldm(&original, level, window_log, 4);
        assert_eq!(
            seq, par,
            "parallel vs sequential stream mismatch for {name}"
        );
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_greedy_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_GREEDY_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_greedy(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM greedy mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_greedy_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_GREEDY_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_greedy(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_greedy(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_LAZY_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_lazy(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM lazy mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_LAZY_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_lazy(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_lazy(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy2_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_LAZY2_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM lazy2 mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy2_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_LAZY2_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_btlazy2_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_BTLAZY2_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_btlazy2(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM btlazy2 mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_btlazy2_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_BTLAZY2_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_btlazy2(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_btlazy2(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_greedy_row_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_GREEDY_ROW_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_greedy(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM greedy-row mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_greedy_row_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_GREEDY_ROW_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_greedy(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_greedy(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy_row_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_LAZY_ROW_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_lazy(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM lazy-row mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy_row_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_LAZY_ROW_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_lazy(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_lazy(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy2_row_fixture_byte_exact_bulk_t1() {
    for &(name, level, window_log) in LDM_LAZY2_ROW_FIXTURE {
        let golden = fixture_ldm(name);
        let original = decompress_ldm_fixture(name);
        let ours = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 1);
        assert_eq!(
            ours, golden,
            "bulk multithread(1) LDM lazy2-row mismatch for {name}"
        );
    }
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn ldm_lazy2_row_fixture_parallel_dispatch_matches_sequential_bulk() {
    for &(name, level, window_log) in LDM_LAZY2_ROW_FIXTURE {
        let original = decompress_ldm_fixture(name);
        let seq = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 1);
        let par = bulk_encode_mt_ldm_lazy2(&original, level, window_log, 4);
        assert_eq!(seq, par, "parallel vs sequential bulk mismatch for {name}");
    }
}
