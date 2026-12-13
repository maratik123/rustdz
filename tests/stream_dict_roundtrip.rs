//! Stream dict round-trip integration tests (Phase 4.3.3).
//!
//! Ported in spirit from bulk dict round-trip behavior, but exercised through
//! the public stream API (`stream::write::Encoder` / `stream::read::Decoder`).

use rustdz::Error;
use std::assert_matches;
use std::cell::RefCell;
use std::io::{Read, Write};

use rustdz::dict::{DecoderDictionary, EncoderDictionary};
use rustdz::stream::read::Decoder;
use rustdz::stream::write::Encoder;

fn train_dict(seed: u8, max_size: usize) -> Vec<u8> {
    let mut samples = Vec::new();
    for i in 0..4u8 {
        let mut s = Vec::new();
        for j in 0..150u32 {
            s.push(seed.wrapping_add((u8::try_from(u32::from(i) + j).unwrap_or(0)) % 7));
        }
        samples.push(s);
    }
    rustdz::dict::from_samples(&samples, max_size).unwrap()
}

fn repeat_text(n: usize) -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog; ";
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(text);
    }
    out.truncate(n);
    out
}

#[test]
fn stream_raw_dict_roundtrip_bulk_and_stream() {
    let dict = b"raw content dictionary, no magic bytes";
    let data = repeat_text(60_000);

    // Write via one big stream, read back with raw dict.
    let mut encoder = Encoder::with_dictionary(Vec::new(), 3, dict).unwrap();
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut d = Decoder::with_dictionary(&compressed[..], dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);

    // Chunked write with raw dict.
    let mut encoder = Encoder::with_dictionary(Vec::new(), 3, dict).unwrap();
    let mut pos = 0;
    while pos < data.len() {
        let end = (pos + 997).min(data.len());
        encoder.write_all(&data[pos..end]).unwrap();
        pos = end;
    }
    let compressed = encoder.finish().unwrap();
    let mut d = Decoder::with_dictionary(&compressed[..], dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn stream_prepared_dict_roundtrip_bulk_and_stream() {
    let dict = train_dict(b'a', 1024);
    let encoder_dict = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let decoder_dict = DecoderDictionary::try_copy(&dict).unwrap();
    let data = repeat_text(60_000);

    let mut encoder = Encoder::with_prepared_dictionary(Vec::new(), &encoder_dict).unwrap();
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut d = Decoder::with_prepared_dictionary(&compressed[..], &decoder_dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);

    let mut encoder = Encoder::with_prepared_dictionary(Vec::new(), &encoder_dict).unwrap();
    let mut pos = 0;
    while pos < data.len() {
        let end = (pos + 4096).min(data.len());
        encoder.write_all(&data[pos..end]).unwrap();
        pos = end;
    }
    let compressed = encoder.finish().unwrap();
    let mut d = Decoder::with_prepared_dictionary(&compressed[..], &decoder_dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn try_with_dictionary_returns_reader_and_err_on_invalid_dict() {
    let corrupt = 0xEC30_A437u32.to_le_bytes();
    let compressed = b"scrambled payload";
    let result = Decoder::try_with_dictionary(&compressed[..], &corrupt);
    assert!(result.is_err());
    let (reader, err) = result.err().expect("invalid dict should fail");
    assert_matches!(err, Error::InvalidDictionary);
    assert_eq!(reader, &compressed[..]);
}

#[test]
fn try_with_prepared_dictionary_accepts_valid_prepared_dict() {
    let dict = train_dict(b'x', 1024);
    let encoder_dict = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let decoder_dict = DecoderDictionary::try_copy(&dict).unwrap();
    let data = b"payload through try_with_prepared_dictionary".to_vec();
    let mut encoder = Encoder::with_prepared_dictionary(Vec::new(), &encoder_dict).unwrap();
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();

    let result = Decoder::try_with_prepared_dictionary(&compressed[..], &decoder_dict);
    assert!(result.is_ok());
    let mut d = result.unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn stream_auto_finish_with_raw_dict_does_not_panic() {
    let dict = b"raw dictionary for auto_finish";
    let data = repeat_text(10_000);
    let mut encoder = Encoder::with_dictionary(Vec::new(), 3, dict)
        .unwrap()
        .auto_finish();
    encoder.write_all(&data).unwrap();
    // Dropping the wrapper finishes the stream automatically.
}

#[test]
fn stream_on_finish_with_prepared_dict_roundtrips() {
    let dict = train_dict(b'm', 1024);
    let encoder_dict = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let decoder_dict = DecoderDictionary::try_copy(&dict).unwrap();
    let data = repeat_text(10_000);
    let captured = RefCell::new(None);
    {
        let mut encoder = Encoder::with_prepared_dictionary(Vec::new(), &encoder_dict)
            .unwrap()
            .on_finish(|result| {
                if let Ok(w) = result {
                    *captured.borrow_mut() = Some(w);
                }
            });
        encoder.write_all(&data).unwrap();
    }
    let compressed = captured.borrow().clone().expect("callback ran");
    let mut d = Decoder::with_prepared_dictionary(&compressed[..], &decoder_dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn stream_dict_id_mismatch_errors_on_read() {
    let dict_a = train_dict(b'a', 1024);
    let dict_b = train_dict(b'z', 1024);
    let encoder_dict = EncoderDictionary::try_copy(&dict_a, 3).unwrap();
    let decoder_dict = DecoderDictionary::try_copy(&dict_b).unwrap();
    let data = b"payload that should only decode with dict A".to_vec();

    let mut encoder = Encoder::with_prepared_dictionary(Vec::new(), &encoder_dict).unwrap();
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut d = Decoder::with_prepared_dictionary(&compressed[..], &decoder_dict).unwrap();
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stream_auto_finish_with_raw_dict_roundtrips_via_on_finish() {
    let dict = b"raw dictionary for auto_finish/on_finish";
    let data = repeat_text(10_000);
    let captured = RefCell::new(None);
    {
        let mut encoder = Encoder::with_dictionary(Vec::new(), 3, dict)
            .unwrap()
            .on_finish(|result| {
                if let Ok(w) = result {
                    *captured.borrow_mut() = Some(w);
                }
            });
        encoder.write_all(&data).unwrap();
    }
    let compressed = captured.borrow().clone().expect("callback ran");
    let mut d = Decoder::with_dictionary(&compressed[..], dict).unwrap();
    let mut back = Vec::new();
    d.read_to_end(&mut back).unwrap();
    assert_eq!(back, data);
}

#[test]
fn try_with_prepared_dictionary_failure_path_is_unreachable_for_valid_dict() {
    // A DecoderDictionary is fully validated at construction time, so
    // `try_with_prepared_dictionary` cannot fail through the public API.
    // zstd-rs's failure path is context-allocation failure of the C DCtx,
    // which is not reproducible in rustdz (no allocation-failure injection).
    let dict = train_dict(b'z', 1024);
    let decoder_dict = DecoderDictionary::try_copy(&dict).unwrap();
    let compressed = b"payload";
    let result = Decoder::try_with_prepared_dictionary(&compressed[..], &decoder_dict);
    let decoder = result.expect("valid prepared dict must be accepted");
    assert_eq!(*decoder.get_ref(), compressed);
}

#[test]
fn try_with_prepared_dictionary_preserves_reader_for_raw_prepared_dict() {
    // Raw-content prepared dict: accepted, reader preserved.
    let decoder_dict = DecoderDictionary::try_copy(b"raw prepared dict").unwrap();
    let compressed = b"payload";
    let result = Decoder::try_with_prepared_dictionary(&compressed[..], &decoder_dict);
    let decoder = result.expect("raw prepared dict must be accepted");
    assert_eq!(*decoder.get_ref(), compressed);
}
