//! Invalid dictionary tests: corrupt dict must be rejected via the public API;
//! a valid raw-content dict round-trips through bulk compress/decompress.
//! Ported in spirit from zstd-rs `tests/invalid_dictionary.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use zstd::Error;
use zstd::dict::{DecoderDictionary, EncoderDictionary};

const CORRUPT: [u8; 16] = [
    0x37, 0xa4, 0x30, 0xec, 0x03, 0x47, 0x2f, 0x23, 0x5b, 0x2d, 0x10, 0x05, 0, 0, 0, 0,
];

#[test]
fn try_copy_rejects_an_invalid_dictionary() {
    assert_matches!(
        EncoderDictionary::try_copy(&CORRUPT, 3),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
    assert_matches!(
        DecoderDictionary::try_copy(&CORRUPT),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn try_new_rejects_an_invalid_encoder_dictionary() {
    assert_matches!(
        EncoderDictionary::try_new(&CORRUPT, 3),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn try_new_rejects_an_invalid_decoder_dictionary() {
    assert_matches!(
        DecoderDictionary::try_new(&CORRUPT),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn try_copy_accepts_a_valid_dictionary() {
    let dict = b"a raw-content dictionary: any bytes without the magic number";
    let encoder = EncoderDictionary::try_copy(dict, 3).unwrap();
    let decoder = DecoderDictionary::try_copy(dict).unwrap();

    let data = b"some data that shares words with the dictionary";
    let frame = zstd::bulk::Compressor::with_prepared_dictionary(&encoder)
        .unwrap()
        .compress(data)
        .unwrap();
    let back = zstd::bulk::Decompressor::with_prepared_dictionary(&decoder)
        .decompress(&frame, data.len())
        .unwrap();
    assert_eq!(back, data);
}

// zstd-rs panics on an invalid dictionary via the compatibility `copy` constructor.
// rustdz has no panic-version constructors; the error path is `try_copy` (covered
// by try_copy_rejects_an_invalid_dictionary above).
