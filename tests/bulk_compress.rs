//! Bulk compressor tests (Phase 3, subtasks 3.2.2 and 3.2.3).

use rustdz::bulk::{Compressor, compress, compress_to_buffer, decompress};
use rustdz::compression_level_range;

#[test]
fn compress_roundtrip() {
    let data = b"hello world, this is a small compressed payload";
    let frame = compress(data, 3).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compress_to_buffer_roundtrip() {
    let data = b"buffered round trip";
    let capacity = rustdz::compress_bound(data.len());
    let mut dest = vec![0u8; capacity];
    let n = compress_to_buffer(data, &mut dest, 3).unwrap();
    let frame = &dest[..n];
    assert_eq!(decompress(frame, data.len()).unwrap(), data);
}

#[test]
fn compress_to_buffer_too_small_errors() {
    let data = b"hello world, this is a small compressed payload";
    let mut dest = [0u8; 4];
    let err = compress_to_buffer(data, &mut dest, 3).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn compress_empty_input() {
    let frame = compress(&[], 3).unwrap();
    assert_eq!(decompress(&frame, 0).unwrap(), []);
}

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
    let mut dest = vec![0u8; rustdz::compress_bound(data.len())];
    let n = c.compress_to_buffer(data, &mut dest).unwrap();
    assert_eq!(decompress(&dest[..n], data.len()).unwrap(), data);
}

#[test]
fn compressor_compress_to_buffer_too_small_errors() {
    let mut c = Compressor::new(3).unwrap();
    let mut dest = [0u8; 4];
    let err = c.compress_to_buffer(b"payload", &mut dest).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn invalid_level_rejected_at_new() {
    let err = Compressor::new(23).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("invalid compression level"));
}

#[test]
fn invalid_level_rejected_in_compress() {
    let err = compress(b"data", 23).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn level_bounds_accepted() {
    // 0 is valid (default); the range endpoints are accepted.
    assert!(Compressor::new(0).is_ok());
    let range = compression_level_range();
    assert!(Compressor::new(*range.start()).is_ok());
    assert!(Compressor::new(*range.end()).is_ok());
}

#[test]
fn set_compression_level_validates() {
    let mut c = Compressor::new(3).unwrap();
    let err = c.set_compression_level(-131_073).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    // Invalid level leaves the compressor usable at the previous level.
    let data = b"still usable";
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn dictionary_paths_are_unsupported() {
    assert!(Compressor::with_dictionary(3, b"dict").is_err());
    let mut c = Compressor::new(3).unwrap();
    assert!(c.set_dictionary(3, b"dict").is_err());
}
