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

/// A growable destination buffer for zstd output where the final size is not
/// known up front (e.g. `Vec<u8>`).
///
/// This is distinct from the fixed-length [`WriteBuf`]: a fixed destination is
/// capped by its length, while this trait appends bytes and extends the buffer
/// as needed.
pub trait GrowableWriteBuf {
    /// The current usable length of the destination.
    fn len(&self) -> usize;
    /// Returns `true` when the destination is empty.
    fn is_empty(&self) -> bool;
    /// Appends `bytes` to the destination; returns the number of bytes written.
    fn push_bytes(&mut self, bytes: &[u8]) -> usize;
    /// Consumes the contents and returns them as a `Vec<u8>`, leaving the
    /// destination empty.
    fn drain_to_vec(&mut self) -> Vec<u8>;
}

impl GrowableWriteBuf for Vec<u8> {
    fn len(&self) -> usize {
        self.len()
    }

    fn is_empty(&self) -> bool {
        self.is_empty()
    }

    fn push_bytes(&mut self, bytes: &[u8]) -> usize {
        self.extend_from_slice(bytes);
        bytes.len()
    }

    fn drain_to_vec(&mut self) -> Vec<u8> {
        std::mem::take(self)
    }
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

#[cfg(test)]
mod growable_tests {
    use super::*;

    #[test]
    fn vec_growable_push_past_len_grows() {
        let mut v = Vec::new();
        assert_eq!(GrowableWriteBuf::len(&v), 0);
        let n = GrowableWriteBuf::push_bytes(&mut v, b"0123456789");
        assert_eq!(n, 10);
        assert_eq!(v.len(), 10);
        GrowableWriteBuf::push_bytes(&mut v, b"abcd");
        assert_eq!(v.len(), 14);
        assert_eq!(&v[..14], b"0123456789abcd");
    }

    #[test]
    fn vec_growable_drain_to_vec_returns_grown_bytes() {
        let mut v = Vec::new();
        GrowableWriteBuf::push_bytes(&mut v, b"hello");
        GrowableWriteBuf::push_bytes(&mut v, b"world");
        let bytes = GrowableWriteBuf::drain_to_vec(&mut v);
        assert_eq!(bytes, b"helloworld");
        assert_eq!(v.len(), 0);
    }
}
