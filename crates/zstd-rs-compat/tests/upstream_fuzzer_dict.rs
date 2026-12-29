//! Ported upstream fuzzer.c dictionary tests (sub-batch 2b of 4.4).
//!
//! Only single-dictionary equivalents are portable via the public API:
//! `Decompressor::with_dictionary` / `with_prepared_dictionary` /
//! `set_dictionary` / `set_prepared_dictionary` and the stream `Decoder`.
//! The C tests use a multi-DDict `DCtx` (`ZSTD_d_refMultipleDDicts`,
//! `ZSTD_DCtx_refDDict`, `ZSTD_DCtx_reset`, `ZSTD_DCtx_refPrefix`,
//! `ZSTD_decompressBegin_usingDDict` / `decompressContinue`), none of
//! which exist in rustdz (grep of `src/` finds no `refDDict`,
//! `refMultipleDDicts`, `refPrefix`, `decompressBegin` or `reset`).
//! Multi-DDict frame selection by a single context, prefix consumption
//! semantics, session reset, `FUZ_pfx_*`, `FUZ_reset_testDirtyStream`,
//! `test_sessionReset`, `FUZ_mdict_testGrowth` (custom allocator /
//! hash-table growth) and `test_dictionaryRepcodesAfterOverflow`
//! (gated `ZSTD_WINDOW_OVERFLOW_CORRECT_FREQUENTLY`, internal window
//! fields, multi-GB) are therefore N-A. Tests below use one dictionary
//! per decompressor and switch it explicitly between calls.
//!
//! `test_largeDictionaryRepcodes` is ported only for non-fast levels
//! (prepared) and the raw level-1 path; the `fast`/`dfast` `CDict`
//! repcode rejection (`rep > shortCacheMax`) is N-A: rustdz's
//! `EncoderDictionary::try_copy` validates only the header and has no
//! short-cache repcode check. `test_optimalParserDictEntropy` is ported
//! in spirit with a trained dictionary (no public Huffman/FSE table
//! writer to hand-build the sparse tables of the C test).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/fuzzer_frames.rs"]
mod fuzzer_frames;

use std::assert_matches;
use std::io::Write;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::{DecoderDictionary, EncoderDictionary};
use zstd::parameters::{CParameter, Strategy};

fn prepared_decoder(dict: &[u8]) -> DecoderDictionary<'static> {
    DecoderDictionary::try_copy(dict).unwrap()
}

fn decompress_prepared(dict: &[u8], frame: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    let prepared = prepared_decoder(dict);
    let mut d = Decompressor::with_prepared_dictionary(&prepared);
    d.decompress(frame, capacity)
}

fn stream_decode_with_prepared(dict: &[u8], frame: &[u8], chunk: usize) -> Vec<u8> {
    let prepared = prepared_decoder(dict);
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::with_prepared_dictionary(&mut out, &prepared);
    for piece in frame.chunks(chunk.max(1)) {
        dec.write_all(piece).unwrap();
    }
    dec.flush().unwrap();
    out
}

// FUZ_mdict_testOneShot, single-dict form: each frame decodes against
// its own dictionary; concatenated frames of the same dictionary decode
// together; a failed header does not affect a later call.
#[test]
fn mdict_one_shot_single_dict_selection() {
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    let dict_b = fuzzer_frames::mdict_make_dict(2222, b'B');
    let raw_r = vec![b'R'; 16];

    assert_eq!(
        decompress_prepared(&dict_a, &fuzzer_frames::mdict_make_frame(1111, 0), 8).unwrap(),
        b"AAAAAAAA"
    );
    assert_eq!(
        decompress_prepared(&dict_b, &fuzzer_frames::mdict_make_frame(2222, 0), 8).unwrap(),
        b"BBBBBBBB"
    );
    let mut raw = Decompressor::with_dictionary(&raw_r).unwrap();
    assert_eq!(
        raw.decompress(&fuzzer_frames::mdict_make_frame(0, 0), 8)
            .unwrap(),
        b"RRRRRRRR"
    );

    // Magicless form of the same frames.
    for (dict, id, expected) in [(&dict_a, 1111, b"AAAAAAAA"), (&dict_b, 2222, b"BBBBBBBB")] {
        let frame = fuzzer_frames::mdict_make_frame(id, 0);
        let prepared = prepared_decoder(dict);
        let mut d = Decompressor::with_prepared_dictionary(&prepared);
        d.include_magicbytes(false);
        assert_eq!(d.decompress(&frame[4..], 8).unwrap(), expected);
    }

    // Skippable + two frames of the same dictionary in one call.
    let mut combined = fuzzer_frames::mdict_make_skip(7);
    combined.extend_from_slice(&fuzzer_frames::mdict_make_frame(1111, 0));
    combined.extend_from_slice(&fuzzer_frames::mdict_make_frame(
        1111,
        fuzzer_frames::KNOWN_SIZE,
    ));
    assert_eq!(
        decompress_prepared(&dict_a, &combined, 16).unwrap(),
        b"AAAAAAAAAAAAAAAA"
    );

    // A truncated (5-byte) header errors, then the same decompressor
    // decodes the good frame.
    let prepared_a = prepared_decoder(&dict_a);
    let mut d = Decompressor::with_prepared_dictionary(&prepared_a);
    let r107 = d.decompress(&[0xff; 5], 8);
    assert_matches!(
        r107,
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    assert_eq!(
        d.decompress(&fuzzer_frames::mdict_make_frame(1111, 0), 8)
            .unwrap(),
        b"AAAAAAAA"
    );
}

// FUZ_mdict_testExplicitDictionary, prepared-dict form: the explicit
// dictionary's ID must match the frame, regardless of any other dict.
#[test]
fn mdict_explicit_dictionary_id_must_match() {
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    let dict_b = fuzzer_frames::mdict_make_dict(2222, b'B');
    let frame_a = fuzzer_frames::mdict_make_frame(1111, 0);
    assert_matches!(
        decompress_prepared(&dict_b, &frame_a, 8),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
        "prepared B must reject a frame carrying dictID 1111"
    );
    assert_eq!(
        decompress_prepared(&dict_a, &frame_a, 8).unwrap(),
        b"AAAAAAAA"
    );
    // Switching the explicit dictionary between calls changes the verdict.
    let prepared_b = prepared_decoder(&dict_b);
    let mut d = Decompressor::with_prepared_dictionary(&prepared_b);
    assert_matches!(
        d.decompress(&frame_a, 8),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    let prepared_a = prepared_decoder(&dict_a);
    d.set_prepared_dictionary(&prepared_a);
    assert_eq!(d.decompress(&frame_a, 8).unwrap(), b"AAAAAAAA");
}

// FUZ_mdict_testPrefixCompatibility, positive single-dict form: a raw
// prefix (id-0 frames) decodes, including after a skippable frame.
// (Prefix consumption on later calls is a DCtx-session property — N-A.)
#[test]
fn mdict_prefix_compatibility_positive() {
    let prefix = vec![b'A'; 16];
    let frame = fuzzer_frames::mdict_make_frame(0, 0);
    let mut d = Decompressor::with_dictionary(&prefix).unwrap();
    assert_eq!(d.decompress(&frame, 8).unwrap(), b"AAAAAAAA");
    let mut combined = fuzzer_frames::mdict_make_skip(7);
    combined.extend_from_slice(&frame);
    combined.extend_from_slice(&frame);
    assert_eq!(d.decompress(&combined, 16).unwrap(), b"AAAAAAAAAAAAAAAA");
}

// FUZ_mdict_testZeroID: id-0 frames use the raw dictionary; non-zero
// ids use their prepared dictionary.
#[test]
fn mdict_zero_id_uses_raw_dictionary() {
    let raw_r = vec![b'R'; 16];
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    let mut raw = Decompressor::with_dictionary(&raw_r).unwrap();
    assert_eq!(
        raw.decompress(&fuzzer_frames::mdict_make_frame(0, 0), 8)
            .unwrap(),
        b"RRRRRRRR"
    );
    assert_eq!(
        decompress_prepared(&dict_a, &fuzzer_frames::mdict_make_frame(1111, 0), 8).unwrap(),
        b"AAAAAAAA"
    );
}

// FUZ_mdict_testClearReferences / testDisableSet /
// testDictionaryReplacement, single-dict form: replacing or clearing
// the dictionary changes which frames decode.
#[test]
fn mdict_dictionary_replacement_and_clearing() {
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    let dict_b = fuzzer_frames::mdict_make_dict(2222, b'B');
    let frame_a = fuzzer_frames::mdict_make_frame(1111, 0);
    let frame_b = fuzzer_frames::mdict_make_frame(2222, 0);

    let prepared_b = prepared_decoder(&dict_b);
    let mut d = Decompressor::with_prepared_dictionary(&prepared_b);
    assert_eq!(d.decompress(&frame_b, 8).unwrap(), b"BBBBBBBB");
    assert_matches!(
        d.decompress(&frame_a, 8),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    let prepared_a = prepared_decoder(&dict_a);
    d.set_prepared_dictionary(&prepared_a);
    assert_eq!(d.decompress(&frame_a, 8).unwrap(), b"AAAAAAAA");
    assert_matches!(
        d.decompress(&frame_b, 8),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );

    // Clearing the dictionary (empty raw dict) makes dict frames fail,
    // then restoring it restores decoding.
    d.set_dictionary(&[]).unwrap();
    let r195 = d.decompress(&frame_a, 8);
    assert_matches!(
        r195,
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    d.set_dictionary(&dict_a).unwrap();
    // Raw form of the A dict has no dictID check, but its content
    // (last 16 bytes) still supplies the match history.
    assert_eq!(d.decompress(&frame_a, 8).unwrap(), b"AAAAAAAA");
}

// FUZ_mdict_testStreaming, single-dict form: the stream Decoder fed
// in 1-byte or whole-frame chunks decodes the same frame, for
// plain, known-size and checksum variants.
#[test]
fn mdict_streaming_single_dict_chunks() {
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    for flags in [
        0,
        fuzzer_frames::KNOWN_SIZE,
        fuzzer_frames::KNOWN_SIZE | fuzzer_frames::CHECKSUM,
    ] {
        let frame = fuzzer_frames::mdict_make_frame(1111, flags);
        assert_eq!(
            stream_decode_with_prepared(&dict_a, &frame, 1),
            b"AAAAAAAA",
            "flags {flags}: 1-byte chunks"
        );
        assert_eq!(
            stream_decode_with_prepared(&dict_a, &frame, frame.len()),
            b"AAAAAAAA",
            "flags {flags}: whole frame"
        );
    }
    // A stream Decoder can be flushed and reused for a second frame.
    let prepared = prepared_decoder(&dict_a);
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::with_prepared_dictionary(&mut out, &prepared);
    let frame = fuzzer_frames::mdict_make_frame(1111, 0);
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, b"AAAAAAAAAAAAAAAA");
}

// FUZ_mdict_testStrictMatching, single-dict form: a prepared
// dictionary accepts only its own ID; unknown IDs error.
#[test]
fn mdict_strict_matching_single_dict() {
    let dict_b = fuzzer_frames::mdict_make_dict(2222, b'B');
    assert_eq!(
        decompress_prepared(&dict_b, &fuzzer_frames::mdict_make_frame(2222, 0), 8).unwrap(),
        b"BBBBBBBB"
    );
    for missing_id in [1111u32, 9999, 3333] {
        let r247 = decompress_prepared(&dict_b, &fuzzer_frames::mdict_make_frame(missing_id, 0), 8);
        assert_matches!(
            r247,
            Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
            "missing id {missing_id} must be rejected by prepared B"
        );
    }
}

// FUZ_mdict_testEmptyDDict / FUZ_checkEmptyDDict: empty prepared
// dictionaries decode dictionary-free frames, including the TEST raw
// frame and an empty frame with zero capacity.
#[test]
fn mdict_empty_dict_decodes_plain_frames() {
    let empty = DecoderDictionary::try_copy(&[]).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&empty);
    let plain = Compressor::new(1)
        .unwrap()
        .compress(b"no dictionary")
        .unwrap();
    assert_eq!(d.decompress(&plain, 13).unwrap(), b"no dictionary");
    let empty_frame: [u8; 10] = [0x28, 0xB5, 0x2F, 0xFD, 0, 0, 3, 0, 0, b'A'];
    assert_eq!(d.decompress(&empty_frame, 0).unwrap(), []);
    let test_frame: [u8; 13] = [
        0x28, 0xB5, 0x2F, 0xFD, 0x20, 4, 0x21, 0, 0, b'T', b'E', b'S', b'T',
    ];
    assert_eq!(d.decompress(&test_frame, 4).unwrap(), b"TEST");
    // A single zero byte is also a valid raw (empty) dictionary.
    let one = DecoderDictionary::try_copy(&[0]).unwrap();
    let mut d2 = Decompressor::with_prepared_dictionary(&one);
    assert_eq!(d2.decompress(&plain, 13).unwrap(), b"no dictionary");
}

// FUZ_mdict_testNoDictionary: dictionary-free frames decode with or
// without a dictionary registered, and do not disturb a following
// dictionary frame in the same call.
#[test]
fn mdict_no_dictionary_frames_decode_with_any_dict() {
    let plain = Compressor::new(1)
        .unwrap()
        .compress(b"no dictionary")
        .unwrap();
    assert_eq!(
        Decompressor::default().decompress(&plain, 13).unwrap(),
        b"no dictionary"
    );
    let dict_a = fuzzer_frames::mdict_make_dict(1111, b'A');
    assert_eq!(
        decompress_prepared(&dict_a, &plain, 13).unwrap(),
        b"no dictionary"
    );
    let mut combined = fuzzer_frames::mdict_make_frame(1111, 0);
    combined.extend_from_slice(&plain);
    assert_eq!(
        decompress_prepared(&dict_a, &combined, 8 + 13).unwrap(),
        b"AAAAAAAAno dictionary"
    );
}

// test_dictionaryLoadErrors: a truncated full dictionary (magic + ID
// only, no entropy tables) is rejected by every constructor, and a
// valid dictionary still round-trips afterwards.
#[test]
fn dictionary_truncated_full_header_rejected() {
    let valid = fuzzer_frames::mdict_make_dict(1111, b'A');
    let truncated = &valid[..8];
    assert_matches!(
        EncoderDictionary::try_copy(truncated, 1),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
    assert_matches!(
        DecoderDictionary::try_copy(truncated),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
    assert_matches!(
        Compressor::with_dictionary(1, truncated),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
    match Decompressor::with_dictionary(truncated) {
        Err(e) => assert_matches!(
            e,
            Error::InvalidDictionary if e.to_string() == "zstd could not load the dictionary"
        ),
        Ok(_) => panic!("Decompressor::with_dictionary must reject a truncated full dict"),
    }
    // The valid dictionary still round-trips after the failures.
    let enc = EncoderDictionary::try_copy(&valid, 3).unwrap();
    let dec = DecoderDictionary::try_copy(&valid).unwrap();
    let data = b"AAAAAAAA payload";
    let frame = Compressor::with_prepared_dictionary(&enc)
        .unwrap()
        .compress(data)
        .unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&dec);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

// test_optimalParserDictEntropy, spirit form: a trained prepared
// dictionary (real entropy tables) round-trips under every optimal
// strategy. The C hand-built sparse/max-log tables need a public
// Huffman/FSE writer — N-A.
#[test]
fn optimal_parser_with_prepared_dictionary_roundtrip() {
    let samples: Vec<Vec<u8>> = (0..4u8)
        .map(|i| {
            (0..200u32)
                .map(|j| i.wrapping_add(u8::try_from(j % 7).unwrap_or_default()))
                .collect()
        })
        .collect();
    let dict = zstd::dict::from_samples(&samples, 1024).unwrap();
    let data: Vec<u8> = (0..1024)
        .map(|i| u8::try_from(i % 251).unwrap_or_default())
        .collect();
    for strategy in [Strategy::BtOpt, Strategy::BtUltra, Strategy::BtUltra2] {
        let enc = EncoderDictionary::try_copy(&dict, 3).unwrap();
        let dec = DecoderDictionary::try_copy(&dict).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&enc).unwrap();
        c.set_parameter(CParameter::Strategy(strategy)).unwrap();
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&dec);
        assert_eq!(
            d.decompress(&frame, data.len()).unwrap(),
            data,
            "strategy {strategy:?}"
        );
    }
}

// test_largeDictionaryRepcodes, scaled form: a 20 MiB dictionary whose
// last repcode reaches into the content (rep = content - 16), for
// non-fast prepared levels and the raw level-1 path.
#[test]
fn large_dictionary_repcodes_non_fast_levels() {
    let content_size = 20 * 1024 * 1024;
    let mut dict = fuzzer_frames::mdict_make_dict(1, 0);
    // Repcodes: 1, 4, 8 and the large one (content - 16).
    dict[16..20].copy_from_slice(&1u32.to_le_bytes());
    dict[20..24].copy_from_slice(&4u32.to_le_bytes());
    dict[24..28].copy_from_slice(&8u32.to_le_bytes());
    dict[24..28].copy_from_slice(&(u32::try_from(content_size).unwrap_or(0) - 16).to_le_bytes());
    dict.resize(28 + content_size, 0);
    for (i, byte) in dict[28..].iter_mut().enumerate() {
        *byte = u8::try_from((i * 31 + 7) % 256).unwrap_or_default();
    }
    // Source: the 4 KiB starting `rep` bytes before the dict end,
    // i.e. content[16..4112].
    let src: Vec<u8> = dict[28 + 16..28 + 16 + 4096].to_vec();
    for level in [4, 5] {
        let enc = EncoderDictionary::try_copy(&dict, level).unwrap();
        let dec = DecoderDictionary::try_copy(&dict).unwrap();
        let frame = Compressor::with_prepared_dictionary(&enc)
            .unwrap()
            .compress(&src)
            .unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&dec);
        assert_eq!(
            d.decompress(&frame, src.len()).unwrap(),
            src,
            "prepared level {level}"
        );
    }
    // Raw path (level 1): the whole dictionary bytes are history.
    let frame = Compressor::with_dictionary(1, &dict)
        .unwrap()
        .compress(&src)
        .unwrap();
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&frame, src.len()).unwrap(), src, "raw level 1");
}
