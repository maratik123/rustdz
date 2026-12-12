//! Internal bounded output sink used by the bulk WriteBuf-paths.
//!
//! Writes go directly into the caller's destination slice, which enforces
//! the destination bound at write time rather than after a copy.

use crate::error::Error;

/// A byte sink. Implemented by `Vec<u8>` (unbounded) and `WriteBuf` (bounded).
pub(crate) trait Sink {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), Error>;
    fn written(&self) -> usize;
}

impl Sink for Vec<u8> {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.extend_from_slice(bytes);
        Ok(())
    }

    fn written(&self) -> usize {
        self.len()
    }
}

/// A bounded write cursor over a `&mut [u8]` destination buffer.
pub(crate) struct WriteBuf<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> WriteBuf<'a> {
    pub(crate) const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl Sink for WriteBuf<'_> {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.pos + bytes.len() > self.buf.len() {
            return Err(Error::DestinationTooSmall);
        }
        self.buf[self.pos..self.pos + bytes.len()].copy_from_slice(bytes);
        self.pos += bytes.len();
        Ok(())
    }

    fn written(&self) -> usize {
        self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_bytes_advances_pos() {
        let mut buf = [0u8; 8];
        let mut sink = WriteBuf::new(&mut buf);
        sink.write_bytes(b"ab").unwrap();
        sink.write_bytes(b"cd").unwrap();
        assert_eq!(sink.written(), 4);
        assert_eq!(&buf[..4], b"abcd");
    }

    #[test]
    fn write_bytes_rejects_overflow() {
        let mut buf = [0u8; 3];
        let mut sink = WriteBuf::new(&mut buf);
        sink.write_bytes(b"abc").unwrap();
        let err = sink.write_bytes(b"d").unwrap_err();
        assert!(matches!(err, Error::DestinationTooSmall));
        assert_eq!(sink.written(), 3);
    }

    #[test]
    fn vec_sink_unbounded() {
        let mut v = Vec::new();
        v.write_bytes(b"hello").unwrap();
        v.write_bytes(b"world").unwrap();
        assert_eq!(sink_len(&v), 10);
    }

    fn sink_len(v: &Vec<u8>) -> usize {
        Sink::written(v)
    }
}
