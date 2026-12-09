//! Pull-based `Read` interfaces for compressing and decompressing.

use std::io::{self, BufRead, BufReader, Read};
use std::marker::PhantomData;

use crate::decompress::frame::decompress_all;
use crate::dict::{DecoderDictionary, EncoderDictionary};
use crate::io_map::{map_error_code, unsupported};

/// Input buffer size used by `Decoder::new`.
const IN_BUFFER_SIZE: usize = 128 * 1024;

/// Recommended output buffer size.
const OUTPUT_BUFFER_SIZE: usize = 128 * 1024;

/// A decoder that decompresses input data from another `Read`.
///
/// Construction does not read from or consume the reader. Decoding happens
/// lazily on the first `Read` call: the whole input is read into memory and
/// decompressed, then served from the output buffer.
///
/// This is an eager read-all: the entire input is buffered and decompressed
/// up front. True streaming lands in Phase 5.
pub struct Decoder<'a, R> {
    reader: R,
    single_frame: bool,
    output: Option<Vec<u8>>,
    pos: usize,
    frame_complete: bool,
    _marker: PhantomData<&'a ()>,
}

impl<R: Read> Decoder<'static, BufReader<R>> {
    /// Creates a new decoder.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn new(reader: R) -> io::Result<Self> {
        Self::try_new(reader).map_err(|(_, error)| error)
    }

    /// Creates a new decoder, returning the original reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn try_new(reader: R) -> Result<Self, (R, io::Error)> {
        let reader = BufReader::with_capacity(IN_BUFFER_SIZE, reader);
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }
}

impl<R: BufRead> Decoder<'static, R> {
    /// Creates a new decoder around a `BufRead`.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn with_buffer(reader: R) -> io::Result<Self> {
        Self::try_with_buffer(reader).map_err(|(_, error)| error)
    }

    /// Creates a decoder around a `BufRead`, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub const fn try_with_buffer(reader: R) -> Result<Self, (R, io::Error)> {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_reader: R, _dictionary: &[u8]) -> io::Result<Self> {
        Err(unsupported())
    }

    /// Creates a decoder using a dictionary, returning the reader on error.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_with_dictionary(reader: R, _dictionary: &[u8]) -> Result<Self, (R, io::Error)> {
        Err((reader, unsupported()))
    }
}

impl<'a, R: BufRead> Decoder<'a, R> {
    /// Creates a new decoder.
    ///
    /// Scaffold — a pure-Rust context type is not available to match zstd-rs's
    /// `&'a mut zstd_safe::DCtx<'static>` parameter, so the context is ignored
    /// and the signature mirrors the reference shape. The decoder behaves
    /// identically to [`Decoder::new`].
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        }
    }

    /// Sets this `Decoder` to stop after the first frame.
    ///
    /// By default, it keeps concatenating frames until EOF is reached.
    #[must_use]
    pub const fn single_frame(mut self) -> Self {
        self.single_frame = true;
        self
    }

    /// Creates a new decoder, using an existing `DecoderDictionary`.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(
        _reader: R,
        _dictionary: &'a DecoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Creates a decoder using a prepared dictionary, returning the reader on error.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_with_prepared_dictionary<'b>(
        reader: R,
        _dictionary: &'a DecoderDictionary<'b>,
    ) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        Err((reader, unsupported()))
    }

    /// Creates a new decoder, using a ref prefix.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_ref_prefix<'b>(_reader: R, _ref_prefix: &'b [u8]) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Creates a decoder using a reference prefix, returning the reader on error.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_with_ref_prefix<'b>(reader: R, _ref_prefix: &'b [u8]) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        Err((reader, unsupported()))
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        OUTPUT_BUFFER_SIZE
    }

    /// Acquire a reference to the underlying reader.
    pub const fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Acquire a mutable reference to the underlying reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Return the inner reader without consuming additional input.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Try to consume the remaining input from the current frame.
    ///
    /// This does not touch the underlying reader if the frame is already
    /// complete or if nothing has been read from this decoder yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the remaining input cannot be consumed.
    pub fn finish_frame(&mut self) -> io::Result<()> {
        if self.output.is_none() {
            // No frame has been started yet (no reads have happened): nothing
            // to consume, matching the reference's no-op case.
            return Ok(());
        }
        if !self.frame_complete {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame is not finished",
            ));
        }
        Ok(())
    }

    /// Return the inner `Read`.
    ///
    /// This tries to consume any remaining input from the current frame first;
    /// any error doing so is ignored.
    pub fn finish(mut self) -> R {
        let _ = self.finish_frame();
        self.into_inner()
    }
}

impl<R: BufRead> Read for Decoder<'_, R> {
    // Eager read-all: buffers and decompresses the whole input on first call;
    // streaming lands in Phase 5.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.output.is_none() {
            let mut input = Vec::new();
            self.reader.read_to_end(&mut input)?;
            let out = decompress_all(&input, self.single_frame).map_err(map_error_code)?;
            self.output = Some(out);
            self.pos = 0;
        }
        let Some(out) = self.output.as_ref() else {
            return Ok(0);
        };
        if self.pos >= out.len() {
            self.frame_complete = true;
            return Ok(0);
        }
        let n = buf.len().min(out.len() - self.pos);
        buf[..n].copy_from_slice(&out[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos >= out.len() {
            self.frame_complete = true;
        }
        Ok(n)
    }

    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let mut total = 0usize;
        loop {
            let mut chunk = [0u8; 4096];
            let n = self.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            total += n;
        }
        Ok(total)
    }
}

/// An encoder that compresses input data from another `Read`.
///
/// Scaffold — not implemented yet.
pub struct Encoder<'a, R> {
    reader: R,
    phantom: PhantomData<&'a ()>,
}

impl<R: Read> Encoder<'static, BufReader<R>> {
    /// Creates a new encoder.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(_reader: R, _level: i32) -> io::Result<Self> {
        Err(unsupported())
    }
}

impl<R: BufRead> Encoder<'static, R> {
    /// Creates a new encoder around a `BufRead`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_buffer(_reader: R, _level: i32) -> io::Result<Self> {
        Err(unsupported())
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_reader: R, _level: i32, _dictionary: &[u8]) -> io::Result<Self> {
        Err(unsupported())
    }
}

impl<'a, R: BufRead> Encoder<'a, R> {
    /// Creates a new encoder which employs the provided context for serialization.
    ///
    /// Scaffold — not implemented yet; the pure-Rust equivalent of zstd-rs's
    /// `&'a mut zstd_safe::CCtx<'static>` is not available, so the context is
    /// ignored. The encoder behaves identically to [`Encoder::new`].
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Creates a new encoder, using an existing `EncoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(
        _reader: R,
        _dictionary: &EncoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        0
    }

    /// Acquire a reference to the underlying reader.
    pub const fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Acquire a mutable reference to the underlying reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Flush any internal buffer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn flush(&mut self, _out: &mut [u8]) -> io::Result<usize> {
        Err(unsupported())
    }

    /// Return the inner `Read`.
    pub fn finish(self) -> R {
        self.reader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{compressed_frame, raw_frame, skippable_frame};

    #[test]
    fn empty_frame_reads_to_empty() {
        let frame = raw_frame(&[], false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn literals_frame_reads() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn checksum_round_trip_ok() {
        let frame = raw_frame(b"checksum me", true);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"checksum me");
    }

    #[test]
    fn checksum_mismatch_errors() {
        let mut frame = raw_frame(b"checksum me", true);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn single_frame_rejects_multi_frame_input() {
        let mut data = raw_frame(b"first", false);
        data.extend_from_slice(&raw_frame(b"second", false));
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap().single_frame();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn single_frame_accepts_single_frame_input() {
        let data = raw_frame(b"first", false);
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap().single_frame();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"first");
    }

    #[test]
    fn skippable_frame_is_skipped() {
        let mut data = skippable_frame(b"ignored");
        data.extend_from_slice(&raw_frame(b"real", false));
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"real");
    }

    #[test]
    fn finish_frame_ok_when_frame_not_started() {
        // No read has happened yet: reference treats this as a no-op, Ok.
        let frame = raw_frame(b"data", false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        assert!(d.finish_frame().is_ok());
    }

    #[test]
    fn finish_frame_errors_when_frame_not_complete() {
        // Read only part of the output: the frame has started but is not done.
        let frame = raw_frame(b"data", false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut buf = [0u8; 2];
        let n = d.read(&mut buf).unwrap();
        assert!(n > 0);
        assert!(d.finish_frame().is_err());
    }

    #[test]
    fn finish_frame_and_finish_return_reader() {
        let frame = raw_frame(b"data", false);
        let mut d = Decoder::new(io::Cursor::new(frame.clone())).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert!(d.finish_frame().is_ok());
        let reader = d.finish();
        assert_eq!(reader.into_inner().into_inner(), frame);
    }

    #[test]
    fn with_context_decodes_like_new() {
        let frame = raw_frame(b"context data", false);
        let context: &mut () = &mut ();
        let mut d = Decoder::with_context(io::Cursor::new(frame), context);
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"context data");
    }

    #[test]
    fn with_buffer_reads() {
        let frame = raw_frame(b"buffered", false);
        let mut d = Decoder::with_buffer(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"buffered");
    }

    #[test]
    fn compressed_frame_reads() {
        let frame = compressed_frame(b"hello");
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello");
    }

    #[test]
    fn malformed_compressed_frame_errors() {
        let mut frame = compressed_frame(b"hello");
        let n = frame.len();
        frame[n - 1] = 1;
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn recommended_output_size_is_nonzero() {
        assert!(Decoder::<io::Cursor<Vec<u8>>>::recommended_output_size() > 0);
    }

    #[test]
    fn with_dictionary_returns_unsupported() {
        let r = Decoder::with_dictionary(io::Cursor::new(Vec::new()), b"dict");
        assert!(r.is_err());
    }

    #[test]
    fn try_with_dictionary_returns_unsupported() {
        let r = Decoder::try_with_dictionary(io::Cursor::new(Vec::new()), b"dict");
        assert!(r.is_err());
    }

    #[test]
    fn with_ref_prefix_returns_unsupported() {
        let r2 =
            Decoder::<io::Cursor<Vec<u8>>>::with_ref_prefix(io::Cursor::new(Vec::new()), b"prefix");
        assert!(r2.is_err());
    }

    #[test]
    fn try_with_ref_prefix_returns_unsupported() {
        let r = Decoder::try_with_ref_prefix(io::Cursor::new(Vec::new()), b"prefix");
        assert!(r.is_err());
    }
}
