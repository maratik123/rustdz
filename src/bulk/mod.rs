//! Compress and decompress data in bulk.

mod compressor;
mod decompressor;

pub use self::compressor::Compressor;
pub use self::decompressor::Decompressor;

use std::io;

/// Compresses a single block of data to the given destination buffer.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_to_buffer(source: &[u8], destination: &mut [u8], level: i32) -> io::Result<usize> {
    Compressor::new(level)?.compress_to_buffer(source, destination)
}

/// Compresses a block of data and returns the compressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress(data: &[u8], level: i32) -> io::Result<Vec<u8>> {
    Compressor::new(level)?.compress(data)
}

/// Decompresses a single block of data to the given destination buffer.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress_to_buffer(source: &[u8], destination: &mut [u8]) -> io::Result<usize> {
    Decompressor::new()?.decompress_to_buffer(source, destination)
}

/// Decompresses a block of data and returns the decompressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress(data: &[u8], capacity: usize) -> io::Result<Vec<u8>> {
    Decompressor::new()?.decompress(data, capacity)
}
