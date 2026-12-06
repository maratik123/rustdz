//! Compress and decompress data in bulk.

use std::io;

/// A bulk compressor. Scaffold — not implemented yet.
pub struct Compressor;

/// A bulk decompressor. Scaffold — not implemented yet.
pub struct Decompressor;

/// Compresses a single block of data to the given destination buffer.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_to_buffer(
    _source: &[u8],
    _destination: &mut [u8],
    _level: i32,
) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses a block of data and returns the compressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress(_data: &[u8], _level: i32) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Decompresses a single block of data to the given destination buffer.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress_to_buffer(_source: &[u8], _destination: &mut [u8]) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Decompresses a block of data and returns the decompressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress(_data: &[u8], _capacity: usize) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}
