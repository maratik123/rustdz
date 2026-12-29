//! Bulk compressor tests (Phase 3, subtasks 3.2.2 and 3.2.3).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use zstd::Error;
use zstd::bulk::{Compressor, compress, compress_to_buffer, decompress};
use zstd::compression_level_range;

#[test]
fn compress_roundtrip() {
    let data = b"hello world, this is a small compressed payload";
    let frame = compress(data, 3).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compress_to_buffer_roundtrip() {
    let data = b"buffered round trip";
    let capacity = zstd::compress_bound(data.len()).unwrap();
    let mut dest = vec![0u8; capacity];
    let n = compress_to_buffer(data, &mut dest, 3).unwrap();
    let frame = &dest[..n];
    assert_eq!(decompress(frame, data.len()).unwrap(), data);
}

#[test]
fn compress_to_buffer_empty_input() {
    let mut dest = vec![0u8; zstd::compress_bound(0).unwrap()];
    let n = compress_to_buffer(&[], &mut dest, 3).unwrap();
    assert!(n > 0 && n <= dest.len());
    assert_eq!(decompress(&dest[..n], 0).unwrap(), []);
}

#[test]
fn compressor_compress_to_buffer_empty_input() {
    let mut c = Compressor::new(3).unwrap();
    let mut dest = vec![0u8; zstd::compress_bound(0).unwrap()];
    let n = c.compress_to_buffer(&[], &mut dest).unwrap();
    assert!(n > 0 && n <= dest.len());
    assert_eq!(decompress(&dest[..n], 0).unwrap(), []);
}

#[test]
fn compress_to_buffer_too_small_errors() {
    let data = b"hello world, this is a small compressed payload";
    let mut dest = [0u8; 4];
    let err = compress_to_buffer(data, &mut dest, 3).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn compress_empty_input() {
    let frame = compress(&[], 3).unwrap();
    assert_eq!(decompress(&frame, 0).unwrap(), []);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn compress_multi_block() {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    let frame = compress(&data, 3).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compressor_roundtrip() {
    let data = b"hello compressed world";
    let mut c = Compressor::new(3).unwrap();
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compressor_compress_to_buffer_roundtrip() {
    let data = b"buffered compressor round trip";
    let mut c = Compressor::new(3).unwrap();
    let mut dest = vec![0u8; zstd::compress_bound(data.len()).unwrap()];
    let n = c.compress_to_buffer(data, &mut dest).unwrap();
    assert_eq!(decompress(&dest[..n], data.len()).unwrap(), data);
}

#[test]
fn compressor_compress_to_buffer_too_small_errors() {
    let mut c = Compressor::new(3).unwrap();
    let mut dest = [0u8; 4];
    let err = c.compress_to_buffer(b"payload", &mut dest).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn invalid_level_rejected_at_new() {
    let err = Compressor::new(23).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidLevel(23) if err.to_string() == "invalid compression level: 23"
    );
}

#[test]
fn invalid_level_rejected_in_compress() {
    let err = compress(b"data", 23).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidLevel(23) if err.to_string() == "invalid compression level: 23"
    );
}

#[test]
fn level_bounds_accepted() {
    // 0 is valid (default); the range endpoints are accepted.
    assert_matches!(Compressor::new(0), Ok(_));
    let range = compression_level_range();
    assert_matches!(Compressor::new(*range.start()), Ok(_));
    assert_matches!(Compressor::new(*range.end()), Ok(_));
}

#[test]
fn set_compression_level_validates() {
    let mut c = Compressor::new(3).unwrap();
    let err = c.set_compression_level(-131_073).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidLevel(-131_073)
            if err.to_string() == "invalid compression level: -131073"
    );
    // Invalid level leaves the compressor usable at the previous level.
    let data = b"still usable";
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compressor_with_dictionary_roundtrip() {
    // Full dict-aware decompression lands in Phase 4.2.3; today the compress
    // path threads the dictionary through settings while the frame is still
    // emitted without a dictId (Phase 4.2.4), so this is a plain round-trip.
    let data = b"payload with a raw dictionary";
    let mut c = Compressor::with_dictionary(3, b"raw prefix").unwrap();
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compressor_with_prepared_dictionary_roundtrip() {
    let dict = zstd::dict::EncoderDictionary::try_new(b"raw prefix", 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
    let data = b"payload with a prepared dictionary";
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compressor_set_dictionary_roundtrip() {
    let mut c = Compressor::new(3).unwrap();
    c.set_dictionary(3, b"raw prefix").unwrap();
    let data = b"payload with a dictionary set on an existing compressor";
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn with_dictionary_invalid_level_rejected() {
    let err = Compressor::with_dictionary(23, b"dict").unwrap_err();
    assert_matches!(
        err,
        Error::InvalidLevel(23) if err.to_string() == "invalid compression level: 23"
    );
}

#[test]
fn set_dictionary_invalid_level_rejected() {
    let mut c = Compressor::new(3).unwrap();
    let err = c.set_dictionary(23, b"dict").unwrap_err();
    assert_matches!(
        err,
        Error::InvalidLevel(23) if err.to_string() == "invalid compression level: 23"
    );
    // The rejected level leaves the previous dictionary unset.
    let data = b"still usable";
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn set_dictionary_rejects_corrupt_full_dict() {
    let mut c = Compressor::new(3).unwrap();
    let err = c
        .set_dictionary(3, &0xEC30_A437u32.to_le_bytes())
        .unwrap_err();
    assert_matches!(
        err,
        Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn decompress_to_buffer_exact_size() {
    let data = b"exact-size buffered round trip payload";
    let frame = compress(data, 3).unwrap();
    let mut dest = vec![0u8; data.len()];
    let n = zstd::bulk::decompress_to_buffer(&frame, &mut dest).unwrap();
    assert_eq!(n, data.len());
    assert_eq!(&dest[..n], data);
}

#[test]
fn decompress_to_buffer_too_small_errors() {
    let data = b"payload that does not fit in the tiny buffer";
    let frame = compress(data, 3).unwrap();
    let mut dest = [0u8; 4];
    let err = zstd::bulk::decompress_to_buffer(&frame, &mut dest).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn decompress_with_insufficient_capacity_errors() {
    let data = b"this needs more than half capacity";
    let frame = compress(data, 3).unwrap();
    let err = decompress(&frame, data.len() / 2).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn decompress_invalid_data_errors() {
    let err = decompress(&[0xFF, 0xFF, 0xFF, 0xFF], 64).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidHeader if err.to_string() == "invalid frame header"
    );
}

#[test]
fn decompressor_upper_bound_matches_recorded_size() {
    let data = b"upper bound frame";
    let frame = compress(data, 3).unwrap();
    assert_eq!(
        zstd::bulk::Decompressor::upper_bound(&frame),
        Some(data.len())
    );
}

#[test]
fn decompressor_upper_bound_on_nonsense_is_none() {
    assert_eq!(zstd::bulk::Decompressor::upper_bound(&[0xFF; 32]), None);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn compress_bound_covers_actual_output() {
    let mut data = Vec::new();
    for i in 0..100_000u32 {
        data.push((i % 251) as u8);
    }
    let frame = compress(&data, 3).unwrap();
    assert!(frame.len() <= zstd::compress_bound(data.len()).unwrap());
}

#[test]
fn single_byte_roundtrip() {
    let data = [0x42u8];
    let frame = compress(&data, 3).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn empty_input_via_compress_to_buffer() {
    let mut dest = vec![0u8; zstd::compress_bound(0).unwrap()];
    let n = compress_to_buffer(&[], &mut dest, 3).unwrap();
    assert_eq!(decompress(&dest[..n], 0).unwrap(), []);
}

#[test]
fn concatenated_frames_roundtrip_and_upper_bound() {
    let a = b"first payload";
    let b = b"second payload";
    let mut joined = compress(a, 3).unwrap();
    joined.extend_from_slice(&compress(b, 3).unwrap());
    let total = a.len() + b.len();
    assert_eq!(
        decompress(&joined, total).unwrap(),
        a.iter().chain(b.iter()).copied().collect::<Vec<u8>>()
    );
    assert_eq!(zstd::bulk::Decompressor::upper_bound(&joined), Some(total));
}

fn level_probe_data() -> Vec<u8> {
    let mut data = Vec::new();
    for i in 0..1000u32 {
        data.extend_from_slice(
            format!("line {i:05}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
    }
    data
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn different_levels_produce_different_output() {
    let data = level_probe_data();
    let outputs: Vec<Vec<u8>> = [1, 3, 10, 22]
        .iter()
        .map(|&l| compress(&data, l).unwrap())
        .collect();
    for i in 0..outputs.len() {
        for j in (i + 1)..outputs.len() {
            assert_ne!(
                outputs[i], outputs[j],
                "levels must produce different output"
            );
        }
    }
}

#[test]
fn compressor_levels_produce_different_output() {
    let data = level_probe_data();
    let mut c = Compressor::new(1).unwrap();
    let out_1 = c.compress(&data).unwrap();
    c.set_compression_level(10).unwrap();
    let out_10 = c.compress(&data).unwrap();
    assert_ne!(out_1, out_10);
}

#[test]
fn level_zero_equals_level_three() {
    let data = level_probe_data();
    assert_eq!(compress(&data, 0).unwrap(), compress(&data, 3).unwrap());
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn roundtrip_for_representative_levels() {
    let data = level_probe_data();
    for level in [1, 3, 10, 22] {
        let frame = compress(&data, level).unwrap();
        assert_eq!(
            decompress(&frame, data.len()).unwrap(),
            data,
            "level {level}"
        );
    }
}
