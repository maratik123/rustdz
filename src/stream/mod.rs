//! Compress and decompress Zstd streams.

use std::io;

/// A stream encoder. Scaffold — not implemented yet.
pub struct Encoder;

/// A stream decoder. Scaffold — not implemented yet.
pub struct Decoder;

/// Decompresses a frame and returns the decompressed size, if recorded.
///
/// Scaffold — not implemented yet.
#[must_use]
pub const fn decompressed_size(_data: &[u8]) -> Option<u64> {
    None
}

/// Decompresses from the given source.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn decode_all<R: io::Read>(_source: R) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Copies decompressed data from source to destination.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn copy_decode<R, W>(_source: R, _destination: W) -> io::Result<()>
where
    R: io::Read,
    W: io::Write,
{
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses all data from the given source and returns the result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn encode_all<R: io::Read>(_source: R, _level: i32) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Copies compressed data from source to destination.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn copy_encode<R, W>(_source: R, _destination: W, _level: i32) -> io::Result<()>
where
    R: io::Read,
    W: io::Write,
{
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses a source of known size and returns the result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_sized<R: io::Read>(_source: R, _level: i32, _size: u64) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses a source of known size into a destination.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_sized_into<R, W>(
    _source: R,
    _destination: W,
    _level: i32,
    _size: u64,
) -> io::Result<()>
where
    R: io::Read,
    W: io::Write,
{
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses a file and returns the result.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_file<P: AsRef<std::path::Path>>(_path: P, _level: i32) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Compresses a file into a destination.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn compress_file_into<P, W>(_path: P, _destination: W, _level: i32) -> io::Result<()>
where
    P: AsRef<std::path::Path>,
    W: io::Write,
{
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}
