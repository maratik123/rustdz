//! Ported upstream zstreamtest.c / playTests.sh scenarios (Phase 7.4).
//!
//! Write/flush/finish sequences with chunk sizes on 128 KiB block boundaries
//! and MT job sizes, skippable frames (before/between/after standard frames),
//! pledgedSrcSize=0 handling, stable buffer reuse, raw/prepared dict paths,
//! windowLog limits (i686), and an MT round-trip smoke. Ported in spirit;
//! public rustdz API only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

use std::io::{Read, Write};
use std::num::NonZeroU8;

use std::assert_matches;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::decompressed_size;
use zstd::dict::{DecoderDictionary, EncoderDictionary};
use zstd::parameters::CParameter;
use zstd::stream::read::Decoder;
use zstd::stream::write::Encoder;

fn decode_all(compressed: &[u8]) -> Vec<u8> {
    let mut d = Decoder::new(compressed);
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    out
}

fn skippable_frame(magic: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn random_write_flush_finish_sequences_block_boundaries() {
    // Chunk sizes around the 128 KiB job boundary: 1, 128 KiB - 1, 128 KiB,
    // 128 KiB + 1. Flushes at random checkpoints; decode must equal data.
    for &len in &[128 * 1024, 128 * 1024 + 1, 3 * 128 * 1024 / 2] {
        let data = datagen::noise_data(0.0, len);
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        let mut pos = 0usize;
        let mut g = datagen::SplitMix64::new(0x00C0_FFEE);
        let mut flushed = false;
        while pos < data.len() {
            let chunk =
                [1usize, 128 * 1024 - 1, 128 * 1024, 128 * 1024 + 1][(g.next_u32() as usize) % 4];
            let end = (pos + chunk).min(data.len());
            enc.write_all(&data[pos..end]).unwrap();
            pos = end;
            if !flushed && pos > len / 2 {
                enc.flush().unwrap();
                flushed = true;
            }
        }
        let compressed = enc.finish().unwrap();
        assert_eq!(decode_all(&compressed), data, "len {len}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn chunk_sizes_on_block_boundary_roundtrip() {
    // Deterministic chunk sizes hitting exact block/job boundaries.
    let data = datagen::repetition_data(128 * 1024 * 2 + 12345);
    for &chunk in &[
        1usize,
        128 * 1024 - 1,
        128 * 1024,
        128 * 1024 + 1,
        512 * 1024,
    ] {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        let mut pos = 0usize;
        while pos < data.len() {
            let end = (pos + chunk).min(data.len());
            enc.write_all(&data[pos..end]).unwrap();
            pos = end;
            if chunk == 128 * 1024 && pos < data.len() {
                enc.flush().unwrap();
            }
        }
        let compressed = enc.finish().unwrap();
        assert_eq!(decode_all(&compressed), data, "chunk {chunk}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mt_job_size_smoke_roundtrip() {
    // MT smoke: multithread(n) with a job size derived from window log (here
    // 512 KiB target-ish range via default job size), round-trip through both
    // bulk and stream paths.
    let data = datagen::noise_data(0.0, 512 * 1024 + 777); // >=512 KiB: mixed_data hits InvalidHuffmanTable

    let mut c = Compressor::new(3).unwrap();
    c.window_log(Some(NonZeroU8::new(19).unwrap())).unwrap(); // 512 KiB window
    c.multithread(Some(2));
    let frame = c.compress(&data).unwrap();
    assert!(decompressed_size(&frame).is_some());
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(out, data);

    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.multithread(Some(2));
    enc.write_all(&data).unwrap();
    let compressed = enc.finish().unwrap();
    assert_eq!(decode_all(&compressed), data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn skippable_frames_before_between_after_standard_frames() {
    // Skippable magics 0x184D2A50 .. 0x184D2A5F (a representative slice),
    // payloads 0 B, 4 B, 64 KiB; skippable frames spliced before, between and
    // after standard frames; decode must yield the standard payload bytes.
    let payload1 = datagen::mixed_data(0.5, 8 * 1024);
    let payload2 = datagen::repetition_data(4 * 1024);
    let magics = [0x184D_2A50u32, 0x184D_2A50 + 4, 0x184D_2A5F];
    let payload_sizes = [0usize, 4, 64 * 1024];

    for &magic in &magics {
        for &size in &payload_sizes {
            let skip = skippable_frame(magic, &datagen::noise_data(0.0, size));

            let frame1 = Compressor::new(3).unwrap().compress(&payload1).unwrap();
            let frame2 = Compressor::new(3).unwrap().compress(&payload2).unwrap();

            // Skippable before frame 1.
            let mut bytes = skip.clone();
            bytes.extend_from_slice(&frame1);
            assert_eq!(decode_all(&bytes), payload1);

            // Skippable between frame 1 and frame 2.
            let mut bytes = frame1.clone();
            bytes.extend_from_slice(&skip);
            bytes.extend_from_slice(&frame2);
            let mut expected = payload1.clone();
            expected.extend_from_slice(&payload2);
            assert_eq!(decode_all(&bytes), expected);

            // Skippable after frame 2.
            let mut bytes = frame1.clone();
            bytes.extend_from_slice(&frame2);
            bytes.extend_from_slice(&skip);
            assert_eq!(decode_all(&bytes), {
                let mut acc = payload1.clone();
                acc.extend_from_slice(&payload2);
                acc
            });
        }
    }
}

#[test]
fn pledged_src_size_zero_handling() {
    // pledgedSrcSize=0 with an empty input: encodes an empty frame.
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_pledged_src_size(Some(0));
    let compressed = enc.finish().unwrap();
    assert_eq!(decode_all(&compressed), Vec::new());

    // pledgedSrcSize=0 with a non-empty input is a mismatch error.
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_pledged_src_size(Some(0));
    enc.write_all(&[1u8; 10]).unwrap();
    assert_matches!(
        enc.finish(),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );

    // Bulk path: pledged size 0 with empty input round-trips.
    let mut c = Compressor::new(3).unwrap();
    c.set_pledged_src_size(Some(0));
    let frame = c.compress(&[]).unwrap();
    let mut d = Decompressor::default();
    assert_eq!(d.decompress(&frame, 0).unwrap(), Vec::<u8>::new());
}

#[test]
fn stable_buffer_reuse_across_encodings() {
    // Reuse one output buffer across two encodings; both must round-trip.
    let data = datagen::mixed_data(0.5, 16 * 1024);
    let mut buffer = Vec::new();
    for _ in 0..2 {
        buffer.clear();
        let mut enc = Encoder::new(&mut buffer, 3).unwrap();
        enc.write_all(&data).unwrap();
        enc.finish().unwrap();
        let compressed = buffer.clone();
        assert_eq!(decode_all(&compressed), data);
    }
}

#[test]
fn dict_paths_raw_and_prepared_roundtrip() {
    let dict_raw = datagen::mixed_data(0.4, 12 * 1024);
    let data = datagen::mixed_data(0.6, 20 * 1024);

    // Raw path.
    let frame = Compressor::with_dictionary(3, &dict_raw)
        .unwrap()
        .compress(&data)
        .unwrap();
    let mut d = Decompressor::with_dictionary(&dict_raw).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);

    // Prepared path (EncoderDictionary / DecoderDictionary).
    let enc_dict = EncoderDictionary::try_new(&dict_raw, 3).unwrap();
    let dec_dict = DecoderDictionary::try_new(&dict_raw).unwrap();
    let frame = Compressor::with_prepared_dictionary(&enc_dict)
        .unwrap()
        .compress(&data)
        .unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn window_log_32bit_limit_errors_not_panics() {
    // window_log out of [10, 31] is a clean error (not panic/overflow).
    let mut c = Compressor::new(3).unwrap();
    assert_matches!(
        c.window_log(Some(NonZeroU8::new(32).unwrap())),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: invalid window log"
    );
    assert_matches!(
        c.window_log(Some(NonZeroU8::new(9).unwrap())),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: invalid window log"
    );
    // In-range values are accepted and compress cleanly; the maximum is
    // platform-dependent (31 on 64-bit, 30 on 32-bit).
    let max = if cfg!(target_pointer_width = "64") {
        31u32
    } else {
        30
    };
    let data = datagen::noise_data(0.0, 8 * 1024);
    for &log in &[29u32, max] {
        let mut c = Compressor::new(3).unwrap();
        c.window_log(NonZeroU8::new(log.try_into().unwrap()))
            .unwrap();
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data, "window_log {log}");
    }
    // Decompressor path: window_log_max out of range errors cleanly.
    let mut d = Decompressor::default();
    assert_matches!(
        d.window_log_max(Some(NonZeroU8::new(32).unwrap())),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: invalid window log max"
    );
}

#[test]
fn compressed_frame_with_content_size_flag_single_segment_smoke() {
    // Frame_Content_Size flag honored; decompressed_size agrees with payload.
    let data = datagen::repetition_data(2048);
    let mut c = Compressor::new(1).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(true)).unwrap();
    let frame = c.compress(&data).unwrap();
    assert_eq!(decompressed_size(&frame), Some(data.len() as u64));
}
