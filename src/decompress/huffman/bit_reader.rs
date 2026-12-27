//! Bit reader for Huffman-coded streams.

use crate::error::Error;

/// Bit reader abstraction for Huffman-coded streams.
pub trait BitReader {
    /// Reads `n` bits, consuming them; the first bit read is the most significant bit of the returned value.
    /// Returns `None` if the stream ends before `n` bits can be read.
    fn read_bits(&mut self, n: u8) -> Option<u32>;

    /// Peeks `n` bits without consuming them.
    fn peek_bits(&mut self, n: u8) -> Option<u32>;

    /// Skips `n` bits without returning them.
    fn skip_bits(&mut self, n: u8) -> Option<()>;
}

/// Concrete bit reader over a Huffman-coded literals-block bitstream (RFC 8878 §4.2.2).
///
/// Mirrors the C reference's `BIT_DStream_t` semantics: reverse-order storage,
/// last byte holds the endMark as its highest set bit.
#[derive(Debug)]
pub struct StreamBitReader<'a> {
    src: &'a [u8],
    start: usize,
    limit_ptr: usize,
    ptr: usize,
    pub(crate) bits_consumed: u32,
    pub(crate) container: u64,
}

impl<'a> StreamBitReader<'a> {
    /// Creates a reader over `src`.
    ///
    /// # Errors
    /// Returns `UnexpectedEof` if `src` is empty, or `InvalidHuffmanCode` if the
    /// last byte is zero (endMark missing).
    pub fn new(src: &'a [u8]) -> Result<Self, Error> {
        if src.is_empty() {
            return Err(Error::UnexpectedEof);
        }
        let last_byte = src[src.len() - 1];
        if last_byte == 0 {
            return Err(Error::InvalidHuffmanCode);
        }
        let highbit = last_byte.ilog2();
        let mut bits_consumed = 8 - highbit;
        let (ptr, container) = if src.len() >= 8 {
            let ptr = src.len() - 8;
            let Some(arr8) = src.get(ptr..).and_then(|s| s.first_chunk::<8>()) else {
                return Err(Error::UnexpectedEof);
            };
            let container = u64::from_le_bytes(*arr8);
            (ptr, container)
        } else {
            let mut container = 0u64;
            for (i, &b) in src.iter().enumerate() {
                container |= u64::from(b) << (8 * i);
            }
            bits_consumed +=
                u32::try_from((8 - src.len()) * 8).map_err(|_| Error::UnexpectedEof)?;
            (0, container)
        };
        Ok(Self {
            src,
            start: 0,
            limit_ptr: 8,
            ptr,
            bits_consumed,
            container,
        })
    }

    /// Returns true if the stream has been consumed exactly to its end.
    ///
    /// The reference implementation provides no explicit end-of-stream marker.
    /// This is a heuristic: the stream is considered finished when the bit
    /// reader has consumed exactly 64 bits and the pointer is back at the start.
    /// It is not a proof that the stream is well-formed; callers must still
    /// validate the decoded output length and the stream's total size.
    ///
    /// Returns true if the stream has been consumed exactly to its end.
    #[must_use]
    pub const fn is_end_of_stream(&self) -> bool {
        self.ptr == self.start && self.bits_consumed == 64
    }

    /// Returns the unconsumed head bytes of the stream (the bytes not yet read).
    ///
    /// The stream is stored in reverse order, so consumed bytes are the tail
    /// `src[ptr..]`; the head `src[..ptr]` is untouched.
    #[must_use]
    pub fn remaining(&self) -> &'a [u8] {
        &self.src[..self.ptr]
    }

    /// Returns true if the stream is not yet finished (unfinished status).
    ///
    /// Mirrors `BIT_reloadDStream() == BIT_DStream_unfinished`.
    pub(crate) fn is_unfinished(&mut self) -> bool {
        matches!(self.reload(), Ok(StreamStatus::Unfinished))
    }

    /// Returns true if the stream has overflowed (more bits requested than present).
    pub(crate) fn is_overflow(&mut self) -> bool {
        matches!(self.reload(), Ok(StreamStatus::Overflow))
    }

    /// Reads `n` bits without reloading or overflow checking, mirroring `BIT_readBits`.
    ///
    /// Returns 0 if the stream is overflowed (stale container).
    pub(crate) fn read_bits_unchecked(&mut self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        let reg_mask = 63u32;
        let v =
            (self.container << (self.bits_consumed & reg_mask)) >> ((64 - u32::from(n)) & reg_mask);
        let bits = u32::try_from(v).unwrap_or(0) & ((1u32 << n) - 1);
        self.bits_consumed += u32::from(n);
        bits
    }

    /// Loads the next container from `src` starting at `ptr` (mirrors the
    /// shared `BIT_reloadDStream` tail-byte load).
    fn load_container(&mut self) -> Result<(), Error> {
        let Some(arr8) = self.src.get(self.ptr..).and_then(|s| s.first_chunk::<8>()) else {
            return Err(Error::UnexpectedEof);
        };
        self.container = u64::from_le_bytes(*arr8);
        Ok(())
    }

    fn reload(&mut self) -> Result<StreamStatus, Error> {
        if self.bits_consumed > 64 {
            return Ok(StreamStatus::Overflow);
        }
        if self.ptr >= self.limit_ptr {
            self.ptr -= (self.bits_consumed >> 3) as usize;
            self.bits_consumed &= 7;
            self.load_container()?;
            return Ok(StreamStatus::Unfinished);
        }
        if self.ptr == self.start {
            if self.bits_consumed < 64 {
                return Ok(StreamStatus::EndOfBuffer);
            }
            return Ok(StreamStatus::Completed);
        }
        let nb_bytes = (self.bits_consumed >> 3) as usize;
        let available = self.ptr - self.start;
        let (result, nb_bytes) = if nb_bytes > available {
            (StreamStatus::EndOfBuffer, available)
        } else {
            (StreamStatus::Unfinished, nb_bytes)
        };
        self.ptr -= nb_bytes;
        self.bits_consumed -= u32::try_from(nb_bytes * 8).map_err(|_| Error::UnexpectedEof)?;
        self.load_container()?;
        Ok(result)
    }
}

enum StreamStatus {
    Unfinished,
    EndOfBuffer,
    Completed,
    Overflow,
}

impl BitReader for StreamBitReader<'_> {
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        Some(self.read_bits_unchecked(n))
    }

    fn peek_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if self.bits_consumed > 64 {
            return Some(0);
        }
        let reg_mask = 63u32;
        let v =
            (self.container << (self.bits_consumed & reg_mask)) >> ((64 - u32::from(n)) & reg_mask);
        let bits = u32::try_from(v).ok()? & ((1u32 << n) - 1);
        Some(bits)
    }

    fn skip_bits(&mut self, n: u8) -> Option<()> {
        if n == 0 {
            return Some(());
        }
        self.bits_consumed += u32::from(n);
        Some(())
    }
}
