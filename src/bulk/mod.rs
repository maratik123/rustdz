//! Compress and decompress data in bulk.

use std::io;

use crate::io_map::{create_bulk_context, vec_with_capacity};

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
    create_bulk_context().map(|()| 0)
}

/// Compresses a block of data and returns the compressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress(_data: &[u8], _level: i32) -> io::Result<Vec<u8>> {
    create_bulk_context().map(|()| Vec::new())
}

/// Decompresses a single block of data to the given destination buffer.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress_to_buffer(_source: &[u8], _destination: &mut [u8]) -> io::Result<usize> {
    create_bulk_context().map(|()| 0)
}

/// Decompresses a block of data and returns the decompressed result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decompress(_data: &[u8], capacity: usize) -> io::Result<Vec<u8>> {
    let out = vec_with_capacity(capacity)?;
    create_bulk_context()?;
    Ok(out)
}
