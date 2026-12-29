//! Bulk dict round-trip integration tests through the public API.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::{DecoderDictionary, EncoderDictionary};

fn train_dict(seed: u8, max_size: usize) -> Vec<u8> {
    let mut samples = Vec::new();
    for i in 0..4u8 {
        let mut s = Vec::new();
        for j in 0..150u32 {
            s.push(seed.wrapping_add((u8::try_from(u32::from(i) + j).unwrap_or(0)) % 7));
        }
        samples.push(s);
    }
    zstd::dict::from_samples(&samples, max_size).unwrap()
}

#[test]
fn raw_dict_roundtrip() {
    let dict = b"raw content dictionary, no magic bytes";
    let data = b"payload compressing with a raw dictionary";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::with_dictionary(dict).unwrap();
    let back = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(back, data);
}

#[test]
fn full_dict_roundtrip() {
    let dict = train_dict(b'a', 1024);
    let encoder = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let decoder = DecoderDictionary::try_copy(&dict).unwrap();
    let data = b"payload compressing with a prepared full dictionary";
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&decoder);
    let back = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(back, data);
}

#[test]
fn full_dict_try_new_roundtrip() {
    let dict = train_dict(b'x', 1024);
    let encoder = EncoderDictionary::try_new(&dict, 3).unwrap();
    let decoder = DecoderDictionary::try_new(&dict).unwrap();
    let data = b"payload compressing with a borrowed full dictionary";
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&decoder);
    let back = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(back, data);
}

#[test]
fn dict_id_mismatch_errors() {
    let dict_a = train_dict(b'a', 1024);
    let dict_b = train_dict(b'z', 1024);
    let encoder = EncoderDictionary::try_copy(&dict_a, 3).unwrap();
    let decoder = DecoderDictionary::try_copy(&dict_b).unwrap();
    let data = b"payload that should be committed by dict A only";
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&decoder);
    let err = d.decompress(&frame, data.len()).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidHeader if err.to_string() == "invalid frame header"
    );
}

#[test]
fn set_dictionary_roundtrip() {
    let dict = b"raw dictionary set on an existing compressor";
    let data = b"payload through set_dictionary";
    let mut c = Compressor::new(3).unwrap();
    c.set_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::default();
    d.set_dictionary(dict).unwrap();
    let back = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(back, data);
}

#[test]
fn set_prepared_dictionary_roundtrip() {
    let dict = train_dict(b'm', 1024);
    let encoder = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let decoder = DecoderDictionary::try_copy(&dict).unwrap();
    let data = b"payload through set_prepared_dictionary";
    let mut c = Compressor::new(3).unwrap();
    c.set_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(data).unwrap();
    let mut d = Decompressor::default();
    d.set_prepared_dictionary(&decoder);
    let back = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(back, data);
}

#[test]
fn set_dictionary_rejects_invalid_full_dict() {
    let mut c = Compressor::new(3).unwrap();
    let corrupt = 0xEC30_A437u32.to_le_bytes();
    let err = c.set_dictionary(3, &corrupt).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
    );
}
