//! Port of the zstd-rs API dict tests flagged "port in 7.3 (dict)" by 7.1.1.
//! Tests use the rustdz public API only; scenarios already covered by
//! `tests/dict_training.rs`, `tests/invalid_dictionary.rs`,
//! `tests/bulk_dict_roundtrip.rs` and `tests/stream_dict_roundtrip.rs` are
//! not duplicated.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::cell::Cell;
use std::io::{BufRead, Cursor, Read, Write};
use std::num::NonZeroU32;
use std::rc::Rc;

// NOTE: the reader recovery tests use plain Result handling to avoid
// requiring Debug on the Decoder (rustdz Decoders are not Debug).

#[path = "common/datagen.rs"]
mod datagen;

use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::{DecoderDictionary, EncoderDictionary};
use zstd::format::header::parse::parse_header;
use zstd::stream::read::Decoder;
use zstd::stream::write::Encoder;

// ---- issue_382: owned-reader recovery on constructor error (dict) ----

const CORRUPT_DICTIONARY: [u8; 16] = [
    0x37, 0xa4, 0x30, 0xec, 0x03, 0x47, 0x2f, 0x23, 0x5b, 0x2d, 0x10, 0x05, 0, 0, 0, 0,
];

#[derive(Debug)]
struct TrackedReader {
    inner: Cursor<&'static [u8]>,
    calls: usize,
    dropped: Rc<Cell<bool>>,
}

impl Read for TrackedReader {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        self.calls += 1;
        self.inner.read(output)
    }
}

impl BufRead for TrackedReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.calls += 1;
        self.inner.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.calls += 1;
        self.inner.consume(amount);
    }
}

impl Drop for TrackedReader {
    fn drop(&mut self) {
        self.dropped.set(true);
    }
}

fn tracked_reader() -> (TrackedReader, Rc<Cell<bool>>) {
    let dropped = Rc::new(Cell::new(false));
    let mut inner = Cursor::new(&b"headerrest of archive"[..]);
    inner.set_position(6);
    let reader = TrackedReader {
        inner,
        calls: 0,
        dropped: dropped.clone(),
    };
    (reader, dropped)
}

#[test]
fn issue_382_dictionary_error_returns_the_owned_reader_without_io() {
    let (reader, dropped) = tracked_reader();
    let result = Decoder::try_with_dictionary(reader, &CORRUPT_DICTIONARY);
    let Err((mut reader, _error)) = result else {
        panic!("construction unexpectedly succeeded");
    };
    assert!(!dropped.get());
    assert_eq!(reader.calls, 0);
    assert_eq!(reader.inner.position(), 6);

    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"rest of archive");
    drop(reader);
    assert!(dropped.get());
}

#[test]
fn issue_382_legacy_dictionary_constructor_still_returns_an_error() {
    let (reader, dropped) = tracked_reader();
    let result = Decoder::with_dictionary(reader, &CORRUPT_DICTIONARY);
    match result {
        Err(e)
            if matches!(e, Error::InvalidDictionary)
                && e.to_string() == "zstd could not load the dictionary" => {}
        _ => panic!("expected InvalidDictionary: zstd could not load the dictionary"),
    }
    assert!(dropped.get());
}

#[test]
fn issue_382_new_and_buffered_constructors_decode_successfully() {
    let payload = b"a valid compressed entry";
    let frame = zstd::encode_all(&payload[..], 3).unwrap();

    let mut decoder = Decoder::new(Cursor::new(&frame));
    assert_eq!(decoder.get_ref().get_ref().position(), 0);
    let mut output = Vec::new();
    decoder.read_to_end(&mut output).unwrap();
    assert_eq!(output, payload);

    let mut decoder = Decoder::with_buffer(&frame[..]);
    assert_eq!(decoder.get_ref().len(), frame.len());
    let mut output = Vec::new();
    decoder.read_to_end(&mut output).unwrap();
    assert_eq!(output, payload);
}

#[test]
fn issue_382_prefix_constructor_decodes_successfully() {
    let prefix = b"some shared content for prefix compression";
    let payload = b"some shared content for prefix compression, plus more";
    let mut encoder = Encoder::with_ref_prefix(Vec::new(), 3, prefix).unwrap();
    encoder.write_all(payload).unwrap();
    let frame = encoder.finish().unwrap();

    let mut decoder = Decoder::try_with_ref_prefix(&frame[..], prefix).unwrap();
    assert_eq!(decoder.get_ref().len(), frame.len());
    let mut output = Vec::new();
    decoder.read_to_end(&mut output).unwrap();
    assert_eq!(output, payload);

    // Drop the frame borrow before trying the fallback comparison.
    let mut decoder = Decoder::try_with_ref_prefix(&frame[..], prefix).unwrap();
    let mut output = Vec::new();
    decoder.read_to_end(&mut output).unwrap();
    assert_eq!(output, payload);
}

#[test]
fn issue_382_invalid_compressed_input_fails_on_read_and_keeps_the_reader() {
    let (reader, dropped) = tracked_reader();
    let mut decoder = Decoder::with_buffer(reader);
    assert_eq!(decoder.get_ref().calls, 0);
    assert_matches!(
        decoder.read(&mut [0u8; 16]),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
    assert!(!dropped.get());
    let calls = decoder.get_ref().calls;
    let reader = decoder.into_inner();
    assert_eq!(reader.calls, calls);
    drop(reader);
    assert!(dropped.get());
}

// ---- raw vs formatted dictionaries with dict_id ----

fn parse_frame_dict_id(frame: &[u8]) -> Option<NonZeroU32> {
    let (header, _) = parse_header(&frame[4..frame.len()]).unwrap();
    header.dict_id
}

#[test]
fn raw_dictionary_frame_has_no_dict_id() {
    let dict = b"raw content dictionary, no magic bytes";
    let data = b"payload compressing with a raw dictionary";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    let frame = c.compress(data).unwrap();
    assert_eq!(parse_frame_dict_id(&frame), None);

    let mut d = Decompressor::with_dictionary(dict).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn formatted_dictionary_roundtrips_and_records_dict_id() {
    let samples = datagen::train_samples(4, 300);
    let trained = zstd::dict::from_samples(&samples, 1024).unwrap();
    let frame_dict_id = u32::from_le_bytes([trained[4], trained[5], trained[6], trained[7]]);
    assert_ne!(frame_dict_id, 0);

    let encoder_dict = EncoderDictionary::try_copy(&trained, 3).unwrap();
    let decoder_dict = DecoderDictionary::try_copy(&trained).unwrap();

    let data = b"formatted-dictionary payload that shares training text";
    let mut c = Compressor::with_prepared_dictionary(&encoder_dict).unwrap();
    let frame = c.compress(data).unwrap();
    assert_eq!(parse_frame_dict_id(&frame), NonZeroU32::new(frame_dict_id));

    let mut d = Decompressor::with_prepared_dictionary(&decoder_dict);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

// ---- errors when dictionary is absent or mismatched ----

#[test]
fn decompress_with_missing_dictionary_errors() {
    // Frames that carry a dict_id cannot be decoded without the dictionary.
    let dict = zstd::dict::from_samples(&datagen::train_samples(4, 300), 1024).unwrap();
    let encoder = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let data = datagen::noise_data(0.0, 3000);
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(&data).unwrap();

    let mut d = Decompressor::default();
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
}

#[test]
fn mismatched_raw_dictionaries_are_not_detectable() {
    // Documented divergence: frames built with a raw dictionary carry no
    // dict_id, so an absent or mismatched raw dictionary on the read side
    // does not error — the frame decodes without the dict. Only a
    // prepared (formatted) dictionary records its id in the header.
    let dict_a = b"raw dictionary used for compression";
    let data = b"payload matching the first dictionary";
    let mut c = Compressor::with_dictionary(3, dict_a).unwrap();
    let frame = c.compress(data).unwrap();

    let mut d = Decompressor::with_dictionary(b"some other raw dictionary attempt").unwrap();
    assert_matches!(d.decompress(&frame, data.len()), Ok(_));
}

#[test]
fn mismatched_formatted_dictionaries_error() {
    let dict_a = zstd::dict::from_samples(&datagen::train_samples(4, 300), 1024).unwrap();
    let dict_b = zstd::dict::from_samples(&datagen::train_samples(8, 300), 1024).unwrap();
    let encoder = EncoderDictionary::try_copy(&dict_a, 3).unwrap();
    let decoder = DecoderDictionary::try_copy(&dict_b).unwrap();
    let data = datagen::noise_data(0.0, 3000);
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    let frame = c.compress(&data).unwrap();

    let mut d = Decompressor::with_prepared_dictionary(&decoder);
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}

// ---- dict x multithread(1)/(0) ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multithread_one_with_raw_dictionary_roundtrips() {
    // The MT path supports raw dictionaries: job 0 is seeded with the
    // external dictionary, and the frame roundtrips through it.
    let dict = b"raw content dictionary, no magic bytes";
    let data = b"payload for the multithread(1)-with-dict roundtrip check";
    let mut c = Compressor::with_dictionary(3, dict).unwrap();
    c.multithread(Some(1));
    let frame = c.compress(data).unwrap();
    let capacity = Decompressor::upper_bound(&frame).unwrap_or(usize::MAX);
    let decoded = Decompressor::with_dictionary(dict)
        .unwrap()
        .decompress(&frame, capacity)
        .unwrap();
    assert_eq!(decoded, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multithread_zero_with_prepared_dictionary_is_rejected() {
    // The MT path does not support dictionaries; passing one must fail fast.
    let samples = datagen::train_samples(4, 300);
    let trained = zstd::dict::from_samples(&samples, 1024).unwrap();
    let encoder = EncoderDictionary::try_copy(&trained, 3).unwrap();
    let data = b"payload for the multithread(0)-with-dict rejection check";
    let mut c = Compressor::with_prepared_dictionary(&encoder).unwrap();
    c.multithread(Some(0));
    let err = c.compress(data).unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)));
}
