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
/// Fixed-length destinations (slices, arrays) must keep `pos + bytes.len() <= capacity()`
/// on every `write_bytes` call and copy the bytes there; `Vec<u8>` is growable and
/// extends to hold the bytes instead. The caller tracks the write position itself.
pub trait WriteBuf {
    /// The total number of bytes the destination can hold. `Vec<u8>` reports
    /// `usize::MAX` (unbounded); fixed-length destinations report their length.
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
/// Appends bytes and extends the buffer as needed. For `Vec<u8>` this matches
/// the growable [`WriteBuf`] impl (which reports unbounded capacity and
/// extends); the trait is kept for callers that want append/len/drain semantics.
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
    /// `Vec<u8>` is growable: capacity is unbounded and writes extend it.
    /// Mirrors zstd-rs (`Vec<u8>` `WriteBuf`: capacity is `capacity()` of the vec,
    /// bytes are initialized by `filled_until`/`set_len`); in pure Rust we grow
    /// instead and truncate to the furthest written byte, matching zstd-rs's
    /// `set_len` semantics (the length ends up equal to the returned byte count).
    fn capacity(&self) -> usize {
        usize::MAX
    }

    fn write_bytes(&mut self, pos: usize, bytes: &[u8]) -> Result<(), Error> {
        let end = pos
            .checked_add(bytes.len())
            .ok_or(Error::DestinationTooSmall)?;
        if end > self.len() {
            self.resize(end, 0u8);
        }
        self[pos..end].copy_from_slice(bytes);
        self.truncate(end);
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
    fn vec_write_bytes_grows_and_truncates_to_furthest_position() {
        let mut v = Vec::new();
        WriteBuf::write_bytes(&mut v, 0, b"ab").unwrap();
        WriteBuf::write_bytes(&mut v, 2, b"cd").unwrap();
        assert_eq!(&v[..4], b"abcd");
        assert_eq!(WriteBuf::capacity(&v), usize::MAX);
        // writes past the current length extend the vec
        assert!(WriteBuf::write_bytes(&mut v, 0, b"abcdefg").is_ok());
        assert_eq!(&v, b"abcdefg");
        // pre-sized destinations truncate trailing zeros down to the written end
        let mut v = vec![0u8; 8];
        WriteBuf::write_bytes(&mut v, 0, b"ab").unwrap();
        assert_eq!(&v, b"ab");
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
