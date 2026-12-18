//! Compress and decompress data in bulk.

pub mod compressor;
pub mod decompressor;

pub use compressor::Compressor;
pub use decompressor::Decompressor;

use crate::error::Error;
use crate::write_buf::WriteBuf;

/// Compresses a single block of data to the given destination buffer.
///
/// Returns the number of bytes written, or an error if something happened
/// (for instance if the destination buffer was too small).
///
/// # Errors
///
/// Returns an error if the destination buffer is too small or the level is invalid.
pub fn compress_to_buffer<C: WriteBuf + ?Sized>(
    source: &[u8],
    destination: &mut C,
    level: i32,
) -> Result<usize, Error> {
    Compressor::new(level)?.compress_to_buffer(source, destination)
}

/// Compresses a block of data and returns the compressed result.
///
/// # Errors
///
/// Returns an error if the level is invalid or the data cannot be encoded.
pub fn compress(data: &[u8], level: i32) -> Result<Vec<u8>, Error> {
    Compressor::new(level)?.compress(data)
}

/// Decompresses a single block of data to the given destination buffer.
///
/// # Errors
///
/// Returns an error if the destination buffer is too small or the data is invalid.
pub fn decompress_to_buffer<C: WriteBuf + ?Sized>(
    source: &[u8],
    destination: &mut C,
) -> Result<usize, Error> {
    Decompressor::default().decompress_to_buffer(source, destination)
}

/// Decompresses a block of data and returns the decompressed result.
///
/// The decompressed data should be at most `capacity` bytes.
///
/// # Errors
///
/// Returns an error if the data exceeds `capacity` or is invalid.
pub fn decompress(data: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    Decompressor::default().decompress(data, capacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::write_buf::WriteBuf;

    /// A simple custom bounded destination for testing `WriteBuf` generics.
    struct BoundedWriter {
        data: Vec<u8>,
        cap: usize,
    }

    impl BoundedWriter {
        fn new(cap: usize) -> Self {
            Self {
                data: Vec::new(),
                cap,
            }
        }
    }

    impl WriteBuf for BoundedWriter {
        fn capacity(&self) -> usize {
            self.cap
        }

        fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error> {
            if pos + bytes.len() > self.cap {
                return Err(Error::DestinationTooSmall);
            }
            if self.data.len() < pos + bytes.len() {
                self.data.resize(pos + bytes.len(), 0);
            }
            self.data[pos..pos + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    #[test]
    fn compress_to_buffer_into_vec_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let mut dest = vec![0u8; crate::compress_bound(data.len()).unwrap()];
        let n = compress_to_buffer(data, &mut dest, 3).unwrap();
        assert!(n > 0 && n <= dest.len());

        let mut out = vec![0u8; data.len()];
        let m = decompress_to_buffer(&dest[..n], &mut out).unwrap();
        assert_eq!(m, data.len());
        assert_eq!(&out[..m], data);
    }

    #[test]
    fn compress_to_buffer_into_custom_bounded_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let bound = crate::compress_bound(data.len()).unwrap();
        let mut writer = BoundedWriter::new(bound);
        let n = compress_to_buffer(data, &mut writer, 3).unwrap();
        assert_eq!(n, writer.data.len());
        assert!(writer.data.starts_with(&[0x28, 0xB5, 0x2F, 0xFD])); // magic bytes

        let mut tiny = BoundedWriter::new(1);
        let err = compress_to_buffer(data, &mut tiny, 3).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");
    }

    #[test]
    fn compressor_compress_to_buffer_into_vec_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let mut c = Compressor::new(3).unwrap();
        let mut dest = vec![0u8; crate::compress_bound(data.len()).unwrap()];
        let n = c.compress_to_buffer(data, &mut dest).unwrap();
        assert!(n > 0 && n <= dest.len());
    }

    #[test]
    fn decompress_to_buffer_into_vec_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let mut dest = vec![0u8; data.len()];
        let n = decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(&dest[..n], data);
    }

    #[test]
    fn decompress_to_buffer_into_custom_bounded_destination() {
        let data = b"hello world";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let mut writer = BoundedWriter::new(data.len());
        let n = decompress_to_buffer(&frame, &mut writer).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(writer.data, data);

        let mut too_small = BoundedWriter::new(data.len() - 1);
        assert!(decompress_to_buffer(&frame, &mut too_small).is_err());
    }

    #[test]
    fn compress_to_buffer_grows_empty_vec_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let mut dest = Vec::new();
        let n = compress_to_buffer(data, &mut dest, 3).unwrap();
        assert!(n > 0);
        assert_eq!(dest.len(), n);
        assert_eq!(&dest[..n][..4], &[0x28, 0xB5, 0x2F, 0xFD]);

        let mut out = Vec::new();
        let m = decompress_to_buffer(&dest, &mut out).unwrap();
        assert_eq!(m, data.len());
        assert_eq!(&out[..m], data);
    }

    #[test]
    fn decompress_to_buffer_grows_empty_vec_destination() {
        let data = b"hello world, this is a longer buffer for testing writes";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let mut dest = Vec::new();
        let n = decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(dest.len(), data.len());
        assert_eq!(&dest[..n], data);
    }

    #[test]
    fn compressor_compress_to_buffer_grows_empty_vec_destination() {
        let data = b"hello world";
        let mut c = Compressor::new(3).unwrap();
        let mut dest = Vec::new();
        let n = c.compress_to_buffer(data, &mut dest).unwrap();
        assert!(n > 0 && dest.len() == n);
    }

    #[test]
    fn decompressor_decompress_to_buffer_grows_empty_vec_destination() {
        let data = b"hello world";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let mut d = Decompressor::default();
        let mut dest = Vec::new();
        let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(dest, data);
    }

    #[test]
    fn decompressor_decompress_to_buffer_into_vec_destination() {
        let data = b"hello world";
        let frame = crate::compress::encode_frame(data, false, 3).unwrap();
        let mut d = Decompressor::default();
        let mut dest = vec![0u8; data.len()];
        let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(&dest[..n], data);
    }
}
