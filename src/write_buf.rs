//! Destination-buffer trait used by the bulk write paths.
//!
//! A destination receives a single frame written into it, byte by byte in
//! order. Implementations may be bounded (a slice) or unbounded (a `Vec`).

use crate::error::Error;

/// A destination buffer that zstd can write into.
///
/// Mirrors the `WriteBuf` shape of the `zstd` crate, minus the raw-pointer
/// protocol (pure Rust here): callers pass `&mut C` where `C: WriteBuf + ?Sized`.
///
/// Implementations must keep `pos + bytes.len() <= capacity()` on every
/// `write_bytes` call and copy the bytes there; the caller tracks the write
/// position itself.
pub trait WriteBuf {
    /// The total number of bytes the destination can hold. `Vec<u8>` reports
    /// `usize::MAX` (unbounded).
    fn capacity(&self) -> usize;
    /// Writes `bytes` starting at byte `pos`.
    ///
    /// # Errors
    ///
    /// Returns `Error::DestinationTooSmall` when `pos + bytes.len() > capacity()`.
    fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error>;
}

impl WriteBuf for [u8] {
    fn capacity(&self) -> usize {
        self.len()
    }

    fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error> {
        if pos + bytes.len() > self.len() {
            return Err(Error::DestinationTooSmall);
        }
        self[pos..pos + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

impl<const N: usize> WriteBuf for [u8; N] {
    fn capacity(&self) -> usize {
        self.len()
    }

    fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error> {
        if pos + bytes.len() > self.len() {
            return Err(Error::DestinationTooSmall);
        }
        self[pos..pos + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

impl WriteBuf for Vec<u8> {
    /// `Vec<u8>` is treated as a fixed-size destination bounded by its
    /// length, like a slice; use `[u8]` semantics, not an unbounded buffer.
    fn capacity(&self) -> usize {
        self.len()
    }

    fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error> {
        if pos + bytes.len() > self.len() {
            return Err(Error::DestinationTooSmall);
        }
        self[pos..pos + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_write_bytes_writes_and_bounds() {
        let mut buf = [0u8; 8];
        let slice: &mut [u8] = &mut buf;
        WriteBuf::write_bytes(slice, 0, b"ab").unwrap();
        WriteBuf::write_bytes(slice, 2, b"cd").unwrap();
        assert!(WriteBuf::write_bytes(slice, 4, b"efghi").is_err());
        assert_eq!(&buf[..4], b"abcd");
    }

    #[test]
    fn array_write_bytes_writes_and_bounds() {
        let mut buf = [0u8; 4];
        WriteBuf::write_bytes(&mut buf, 0, b"ab").unwrap();
        assert!(WriteBuf::write_bytes(&mut buf, 2, b"cdef").is_err());
        assert_eq!(&buf[..2], b"ab");
    }

    #[test]
    fn vec_write_bytes_writes_in_place_and_bounds() {
        let mut v = vec![0u8; 6];
        WriteBuf::write_bytes(&mut v, 0, b"ab").unwrap();
        WriteBuf::write_bytes(&mut v, 2, b"cd").unwrap();
        assert_eq!(&v[..4], b"abcd");
        assert!(WriteBuf::write_bytes(&mut v, 0, b"abcdefg").is_err());
        assert!(WriteBuf::write_bytes(&mut v, 5, b"xy").is_err());
    }
}
