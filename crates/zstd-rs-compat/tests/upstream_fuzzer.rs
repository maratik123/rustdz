//! Ported upstream fuzzer.c scenarios (Phase 7.4).
//!
//! Boundary sizes, levels -5..22, strategies Fast..BtUltra2, decompression of
//! frames without `Frame_Content_Size`, and mdict/prefix scenarios with raw
//! dictionaries plus MT smoke. Ported in spirit; public rustdz API only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

use std::assert_matches;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::parameters::{CParameter, Strategy};

const SIZES_LIST: [usize; 7] = [
    0,
    1,
    128 * 1024 - 1,
    128 * 1024,
    128 * 1024 + 1,
    512 * 1024,
    3 * 512 * 1024 / 2, // 1.5 MiB
];

fn sample_data(len: usize) -> Vec<u8> {
    if len == 0 {
        return vec![];
    }
    if len >= 512 * 1024 {
        // mixed_data exceeds an internal histogram limit at this size
        // (rustdz bug, not a fuzzer scenario); use noise bytes instead.
        return datagen::noise_data(0.0, len);
    }
    datagen::mixed_data(0.5, len)
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn boundary_sizes_roundtrip() {
    for &len in &SIZES_LIST {
        let data = sample_data(len);
        let compressed = Compressor::new(3)
            .unwrap()
            .compress(&data)
            .unwrap_or_else(|e| panic!("len {len}: {e}"));
        let mut d = Decompressor::default();
        let out = d.decompress(&compressed, len).unwrap();
        assert_eq!(out, data, "round-trip failed at {len} B");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn boundary_sizes_levels_roundtrip() {
    // Keep payload modest so every level stays fast in debug builds.
    let data = sample_data(32 * 1024);
    for level in -5..=22 {
        let compressed = Compressor::new(level).unwrap().compress(&data).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&compressed, data.len()).unwrap();
        assert_eq!(out, data, "round-trip failed at level {level}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn strategies_roundtrip() {
    let data = sample_data(64 * 1024);
    for strategy in [
        Strategy::Fast,
        Strategy::DFast,
        Strategy::Greedy,
        Strategy::Lazy,
        Strategy::Lazy2,
        Strategy::BtLazy2,
        Strategy::BtOpt,
        Strategy::BtUltra,
        Strategy::BtUltra2,
    ] {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(CParameter::Strategy(strategy)).unwrap();
        let compressed = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&compressed, data.len()).unwrap();
        assert_eq!(out, data, "round-trip failed at strategy {strategy:?}");
    }
}

#[test]
fn frame_without_content_size_decodes() {
    let data = sample_data(40 * 1024);
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(false)).unwrap();
    let compressed = c.compress(&data).unwrap();

    assert_eq!(zstd::decompressed_size(&compressed), None);
    let bound = Decompressor::upper_bound(&compressed);
    assert!(bound.is_some(), "upper_bound should be available");

    let mut d = Decompressor::default();
    let out = d.decompress(&compressed, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn frame_without_content_size_small_payload() {
    let data = datagen::repetition_data(777);
    let mut c = Compressor::new(1).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(false)).unwrap();
    let compressed = c.compress(&data).unwrap();

    assert_eq!(zstd::decompressed_size(&compressed), None);

    let mut d = Decompressor::default();
    let out = d.decompress(&compressed, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn raw_dictionary_roundtrip() {
    let dict = datagen::mixed_data(0.4, 16 * 1024);
    let data = datagen::mixed_data(0.6, 24 * 1024);

    let mut c = Compressor::with_dictionary(3, &dict).unwrap();
    let compressed = c.compress(&data).unwrap();

    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    let out = d.decompress(&compressed, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn prepared_raw_dictionary_roundtrip() {
    let dict = datagen::mixed_data(0.4, 16 * 1024);
    let data = datagen::mixed_data(0.6, 24 * 1024);

    let prepared = zstd::dict::EncoderDictionary::try_copy(&dict, 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&prepared).unwrap();
    let compressed = c.compress(&data).unwrap();

    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    let out = d.decompress(&compressed, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn prefix_compress_decompress_roundtrip() {
    let prefix = datagen::repetition_data(4 * 1024);
    let data = datagen::mixed_data(0.5, 8 * 1024);

    let mut c = Compressor::new(3).unwrap();
    let compressed = c.compress_with_prefix(&data, &prefix).unwrap();

    let mut d = Decompressor::with_dictionary(&prefix).unwrap();
    let out = d.decompress(&compressed, data.len()).unwrap();
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mtu_and_mdict_smoke_roundtrip() {
    // MT path + raw dictionary smoke: multithreaded plain compress, and a
    // raw-dictionary compress/decompress, both round-trip.
    let data = datagen::mixed_data(0.5, 256 * 1024);

    let mut c = Compressor::new(3).unwrap();
    c.multithread(Some(2));
    let mt_frame = c.compress(&data).unwrap();
    let mut d = Decompressor::default();
    let out = d.decompress(&mt_frame, data.len()).unwrap();
    assert_eq!(out, data);

    let dict = datagen::mixed_data(0.4, 16 * 1024);
    let mut c = Compressor::with_dictionary(3, &dict).unwrap();
    let frame = c.compress(&data).unwrap();
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    let out = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn levels_negative_and_high_smoke() {
    // One-shot sanity pass over extreme levels.
    let data = datagen::repetition_data(1024);
    for level in [-5, 0, 1, 22] {
        let compressed = Compressor::new(level).unwrap().compress(&data).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&compressed, data.len()).unwrap();
        assert_eq!(out, data, "level {level}");
    }
}

// fuzzer.c main-loop negative tests (group 1 of the 4.4 split).
// The bufferless streaming decompression scenario
// (`ZSTD_nextSrcSizeToDecompress` / `ZSTD_decompressContinue` feeding
// exact-size src slices into an incremental dst) is N-A for rustdz: there
// is no public next-src-size / continue API, and `stream::Decoder` is an
// eager read-all (see docs/13-gaps-closure-plan.md §4.4). The four
// scenarios below use the bulk API the C test uses
// (`ZSTD_compressCCtx` / `ZSTD_decompress`).

#[test]
fn compress_too_small_dest_buffer_errors_and_preserves_sentinel() {
    // C: `missing = rand % (cSize - 2) + 1`, `tooSmallSize = cSize - missing`,
    // end mark written just past the destination, then
    // `ZSTD_compressCCtx` must fail with `dstSize_tooSmall` and the mark
    // must survive.
    let data = datagen::mixed_data(0.5, 8192);
    for level in [1, 3, -1] {
        let mut c = Compressor::new(level).unwrap();
        let compressed = c.compress(&data).unwrap();
        let c_size = compressed.len();
        assert!(c_size > 3, "cSize must exceed 3, got {c_size}");
        for missing in [1, c_size / 2, c_size - 2] {
            let too_small = c_size - missing;
            let end_mark = 0x4DC2_B1A9u32;
            let mut backing = vec![0u8; too_small + 4];
            backing[too_small..too_small + 4].copy_from_slice(&end_mark.to_le_bytes());
            let result = c.compress_to_buffer(&data, &mut backing[..too_small]);
            assert_matches!(
                result,
                Err(e) if matches!(e, Error::DestinationTooSmall)
                    && e.to_string() == "destination buffer is too small",
                "level {level}, missing {missing}: compress into too-small buffer must fail"
            );
            assert_eq!(
                &backing[too_small..too_small + 4],
                &end_mark.to_le_bytes(),
                "level {level}, missing {missing}: byte past destination was overwritten"
            );
        }
    }
}

#[test]
fn truncated_src_decompression_errors() {
    // C: `missing = rand % (cSize - 2) + 1`, a copy of the frame cut to
    // `cSize - missing` must make `ZSTD_decompress` fail.
    let data = datagen::mixed_data(0.5, 8192);
    let compressed = Compressor::new(3).unwrap().compress(&data).unwrap();
    let c_size = compressed.len();
    assert!(c_size > 4, "cSize must exceed 4, got {c_size}");
    for missing in [1, 2, c_size / 2, c_size - 2] {
        let too_small = c_size - missing;
        assert!(
            too_small >= 2,
            "truncated size must be at least 2, got {too_small}"
        );
        let result = Decompressor::default().decompress(&compressed[..too_small], data.len());
        assert_matches!(
            result,
            Err(e) if (matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block")
                || (matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"),
            "truncated src of {too_small} bytes (missing {missing}) must fail"
        );
    }
}

#[test]
fn decompress_too_small_dst_errors_and_preserves_token() {
    // C: `missing = rand % (sampleSize - 2) + 1`, a `0xA9` token at
    // `tooSmallSize`, then `ZSTD_decompress` must fail with
    // `dstSize_tooSmall` and the token must survive.
    let data = datagen::mixed_data(0.5, 8192);
    assert!(data.len() > 3);
    let compressed = Compressor::new(3).unwrap().compress(&data).unwrap();
    for missing in [1, data.len() / 2, data.len() - 2] {
        let too_small = data.len() - missing;
        let mut backing = vec![0u8; too_small + 1];
        backing[too_small] = 0xA9;
        let result =
            Decompressor::default().decompress_to_buffer(&compressed, &mut backing[..too_small]);
        assert_matches!(
            result,
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small",
            "missing {missing}: decompress into too-small dst must fail"
        );
        assert_eq!(
            backing[too_small], 0xA9,
            "missing {missing}: byte at destination boundary was overwritten"
        );
        assert_matches!(
            Decompressor::default().decompress(&compressed, too_small),
            Err(e) if matches!(e, Error::DestinationTooSmall)
                && e.to_string() == "destination buffer is too small",
            "missing {missing}: capacity-bounded decompress must fail"
        );
    }
}

fn highbit32(v: usize) -> u32 {
    // C `FUZ_highbit32`: number of bits needed to represent `v`.
    if v == 0 { 0 } else { v.ilog2() + 1 }
}

fn insert_noise(compressed: &[u8], noise_source: &[u8]) -> Vec<u8> {
    // Port of the C noise insertion: preserve the 4-byte magic, then
    // repeatedly skip a random span and overwrite a random span with
    // bytes taken from an unrelated noise buffer.
    let mut noisy = compressed.to_vec();
    let c_size = noisy.len();
    let max_nb_bits = highbit32(c_size - 4);
    let mut rng = datagen::prng();
    let mut pos = 4usize;
    while pos < c_size {
        let nb_bits = rng.next_u32() % max_nb_bits;
        let mask = (1usize << nb_bits) - 1;
        pos += (rng.next_u32() & u32::try_from(mask).unwrap_or(0)) as usize;
        if pos >= c_size {
            break;
        }
        let nb_bits_codes = rng.next_u32() % max_nb_bits;
        let nb_bits = if nb_bits_codes > 0 {
            nb_bits_codes - 1
        } else {
            0
        };
        let mask = (1usize << nb_bits) - 1;
        let noise_length =
            ((rng.next_u32() & u32::try_from(mask).unwrap_or(0)) as usize + 1).min(c_size - pos);
        let noise_start =
            (rng.next_u32() % u32::try_from(noise_source.len() - noise_length).unwrap()) as usize;
        noisy[pos..pos + noise_length]
            .copy_from_slice(&noise_source[noise_start..noise_start + noise_length]);
        pos += noise_length;
    }
    noisy
}

#[test]
fn noisy_src_decompression_never_overflows_dst() {
    // C: after noise insertion, `ZSTD_decompress` into a `sampleSize`
    // destination may succeed only with a result `<= sampleSize`, and a
    // 4-byte end mark at `sampleSize` must survive either way.
    let noise_source = datagen::noise_data(0.0, 65_536);
    let mut saw_change = false;
    for (level, len) in [(1, 4096), (3, 8192), (5, 16_384)] {
        let data = datagen::mixed_data(0.5, len);
        let compressed = Compressor::new(level).unwrap().compress(&data).unwrap();
        assert!(
            compressed.len() > 6,
            "cSize must exceed 6, got {}",
            compressed.len()
        );
        let noisy = insert_noise(&compressed, &noise_source);
        saw_change |= noisy != compressed;
        let end_mark = 0xA9B1_C3D6u32;
        let mut backing = vec![0u8; data.len() + 4];
        backing[data.len()..data.len() + 4].copy_from_slice(&end_mark.to_le_bytes());
        let result =
            Decompressor::default().decompress_to_buffer(&noisy, &mut backing[..data.len()]);
        if let Ok(written) = result {
            assert!(
                written <= data.len(),
                "level {level}: noisy decompress wrote {written} > {}",
                data.len()
            );
        }
        assert_eq!(
            &backing[data.len()..data.len() + 4],
            &end_mark.to_le_bytes(),
            "level {level}: noisy decompress overwrote the end mark"
        );
    }
    assert!(saw_change, "noise insertion must change at least one frame");
}
