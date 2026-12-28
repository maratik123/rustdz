//! Free functions for compressing and decompressing streams.

use std::io;

use crate::decompress::frame::decompress_all as decompress_all_data;
use crate::error::Error;
use crate::format::header::parse::parse_header;
use crate::format::magic::check_magic;

/// Decompresses a frame and returns the decompressed size, if recorded.
#[must_use]
pub fn decompressed_size(data: &[u8]) -> Option<u64> {
    if check_magic(data).is_err() {
        return None;
    }
    let (header, _) = parse_header(&data[4..]).ok()?;
    // Reserved sentinel sizes (`ZSTD_CONTENTSIZE_ERROR` / `_UNKNOWN`) are
    // not a recorded size.
    let content_size = header.content_size?;
    if content_size >= u64::MAX - 1 {
        return None;
    }
    Some(content_size)
}

/// Decompresses from the given source.
///
/// # Errors
///
/// Returns an error if the data is invalid.
pub fn decode_all<R: io::Read>(source: R) -> Result<Vec<u8>, Error> {
    let mut input = Vec::new();
    let mut source = source;
    source.read_to_end(&mut input).map_err(Error::from)?;
    let out = decompress_all_data(&input, false)?;
    Ok(out)
}

/// Copies decompressed data from source to destination.
///
/// # Errors
///
/// Returns an error if the data is invalid or the destination write fails.
pub fn copy_decode<R, W>(source: R, mut destination: W) -> Result<(), Error>
where
    R: io::Read,
    W: io::Write,
{
    let mut input = Vec::new();
    let mut source = source;
    source.read_to_end(&mut input).map_err(Error::from)?;
    let out = decompress_all_data(&input, false)?;
    destination.write_all(&out).map_err(Error::from)?;
    Ok(())
}

/// Compresses all data from the given source and returns the result.
///
/// A level of `0` uses zstd's default (currently `3`).
///
/// # Errors
///
/// Returns an error if the data cannot be read or compressed.
pub fn encode_all<R: io::Read>(source: R, level: i32) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    copy_encode(source, &mut result, level)?;
    Ok(result)
}

/// Copies compressed data from source to destination.
///
/// A level of `0` uses zstd's default (currently `3`).
///
/// # Errors
///
/// Returns an error if the data cannot be read or compressed or if writing fails.
pub fn copy_encode<R, W>(source: R, destination: W, level: i32) -> Result<(), Error>
where
    R: io::Read,
    W: io::Write,
{
    let mut encoder = crate::stream::write::Encoder::new(destination, level)?;
    let mut source = source;
    io::copy(&mut source, &mut encoder).map_err(Error::from)?;
    encoder.finish()?;
    Ok(())
}

/// Compresses a source of known size and returns the result.
///
/// The size is recorded in the frame header.
///
/// # Errors
///
/// Returns an error if the data cannot be read or compressed.
pub fn compress_sized<R: io::Read>(source: R, level: i32, size: u64) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    compress_sized_into(source, &mut result, level, size)?;
    Ok(result)
}

/// Compresses a source of known size into a destination.
///
/// The size is recorded in the frame header.
///
/// # Errors
///
/// Returns an error if the data cannot be read or compressed or if writing fails.
pub fn compress_sized_into<R, W>(
    mut source: R,
    destination: W,
    level: i32,
    size: u64,
) -> Result<(), Error>
where
    R: io::Read,
    W: io::Write,
{
    let mut encoder = crate::stream::write::Encoder::new(destination, level)?;
    encoder.set_pledged_src_size(Some(size));
    io::copy(&mut source, &mut encoder).map_err(Error::from)?;
    encoder.finish()?;
    Ok(())
}

/// Compresses a file and returns the result.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or read or the data cannot be compressed.
pub fn compress_file<P: AsRef<std::path::Path>>(path: P, level: i32) -> Result<Vec<u8>, Error> {
    let mut result = Vec::new();
    compress_file_into(path, &mut result, level)?;
    Ok(result)
}

/// Compresses a file into a destination.
///
/// # Errors
///
/// Returns an error if the file cannot be opened or read or the data cannot be compressed or if writing fails.
pub fn compress_file_into<P, W>(path: P, destination: W, level: i32) -> Result<(), Error>
where
    P: AsRef<std::path::Path>,
    W: io::Write,
{
    let file = std::fs::File::open(path).map_err(Error::from)?;
    let size = file.metadata().map_err(Error::from)?.len();
    let source = io::BufReader::with_capacity(128 * 1024, file);
    compress_sized_into(source, destination, level, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::raw_frame;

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

    #[test]
    fn encode_all_round_trip() {
        let data: Vec<u8> = (0..30_000u32).map(|i| (i % 251) as u8).collect();
        let frame = encode_all(data.as_slice(), 3).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn copy_encode_round_trip() {
        let data = b"copy encode me".to_vec();
        let mut frame = Vec::new();
        copy_encode(data.as_slice(), &mut frame, 3).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn compress_sized_round_trip() {
        let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
        let frame = compress_sized(data.as_slice(), 3, data.len() as u64).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn compress_sized_into_round_trip() {
        let data = b"compress sized into me".to_vec();
        let mut frame = Vec::new();
        compress_sized_into(data.as_slice(), &mut frame, 3, data.len() as u64).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn compress_file_round_trip() {
        let dir = std::env::temp_dir();
        let path = dir.join("rustdz_compress_file_test.bin");
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let frame = compress_file(&path, 3).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn compress_file_into_round_trip() {
        let dir = std::env::temp_dir();
        let path = dir.join("rustdz_compress_file_into_test.bin");
        let data = b"compress file into".to_vec();
        std::fs::write(&path, &data).unwrap();
        let mut frame = Vec::new();
        compress_file_into(&path, &mut frame, 3).unwrap();
        let got = decode_all(io::Cursor::new(frame)).unwrap();
        assert_eq!(got, data);
        std::fs::remove_file(&path).ok();
    }
}
