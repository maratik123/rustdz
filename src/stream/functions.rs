//! Free functions for compressing and decompressing streams.

use std::io;

use crate::decompress::frame::decompress_all as decompress_all_data;
use crate::format::header::parse_header;
use crate::format::magic::check_magic;
use crate::io_map::map_error_code;

/// Decompresses a frame and returns the decompressed size, if recorded.
#[must_use]
pub fn decompressed_size(data: &[u8]) -> Option<u64> {
    if check_magic(data).is_err() {
        return None;
    }
    let (header, _) = parse_header(&data[4..]).ok()?;
    header.content_size
}

/// Decompresses from the given source.
///
/// # Errors
///
/// Returns an error if the data is invalid.
pub fn decode_all<R: io::Read>(source: R) -> io::Result<Vec<u8>> {
    let mut input = Vec::new();
    let mut source = source;
    source.read_to_end(&mut input)?;
    let out = decompress_all_data(&input, false).map_err(map_error_code)?;
    Ok(out)
}

/// Copies decompressed data from source to destination.
///
/// # Errors
///
/// Returns an error if the data is invalid or the destination write fails.
pub fn copy_decode<R, W>(source: R, mut destination: W) -> io::Result<()>
where
    R: io::Read,
    W: io::Write,
{
    let mut input = Vec::new();
    let mut source = source;
    source.read_to_end(&mut input)?;
    let out = decompress_all_data(&input, false).map_err(map_error_code)?;
    destination.write_all(&out)?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::checksum::{checksum, write_checksum};
    use crate::format::header::{FrameHeader, write_header};
    use crate::format::magic::write_magic;

    fn single_segment_header(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let header = FrameHeader {
            window_size: content.len() as u64,
            single_segment: true,
            checksum: with_checksum,
            content_size: Some(content.len() as u64),
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out
    }

    fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
        let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        v.to_le_bytes()[..3].try_into().unwrap()
    }

    fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let mut out = single_segment_header(content, with_checksum);
        out.extend_from_slice(&block_header(
            true,
            0,
            u32::try_from(content.len()).unwrap(),
        ));
        out.extend_from_slice(content);
        if with_checksum {
            write_checksum(checksum(content), &mut out);
        }
        out
    }

    #[test]
    fn decompressed_size_reads_content_size() {
        let frame = raw_frame(b"hello", false);
        assert_eq!(decompressed_size(&frame), Some(5));
    }

    #[test]
    fn decode_all_reads_frame() {
        let frame = raw_frame(b"hello world", false);
        let out = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn copy_decode_writes_destination() {
        let frame = raw_frame(b"copy me", false);
        let mut dest = Vec::new();
        copy_decode(io::Cursor::new(frame), &mut dest).unwrap();
        assert_eq!(dest, b"copy me");
    }

    #[test]
    fn decode_all_with_checksum_ok() {
        let frame = raw_frame(b"checksum me", true);
        let out = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(out, b"checksum me");
    }
}
