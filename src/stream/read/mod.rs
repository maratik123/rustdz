//! Pull-based `Read` interfaces for compressing and decompressing.

use std::io::{self, BufRead, BufReader, Read};

use crate::dict::{DecoderDictionary, EncoderDictionary};

/// A decoder that decompresses input data from another `Read`.
///
/// Scaffold — not implemented yet.
pub struct Decoder<'a, R> {
    reader: R,
    phantom: std::marker::PhantomData<&'a ()>,
}

/// An encoder that compresses input data from another `Read`.
///
/// Scaffold — not implemented yet.
pub struct Encoder<'a, R> {
    reader: R,
    phantom: std::marker::PhantomData<&'a ()>,
}

impl<R: Read> Decoder<'static, BufReader<R>> {
    /// Creates a new decoder.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(_reader: R) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a new decoder, returning the original reader on error.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_new(reader: R) -> Result<Self, (R, io::Error)> {
        Err((
            reader,
            io::Error::new(io::ErrorKind::Unsupported, "not implemented"),
        ))
    }
}

impl<R: BufRead> Decoder<'static, R> {
    /// Creates a new decoder around a `BufRead`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_buffer(_reader: R) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a decoder around a `BufRead`, returning the reader on error.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_with_buffer(reader: R) -> Result<Self, (R, io::Error)> {
        Err((
            reader,
            io::Error::new(io::ErrorKind::Unsupported, "not implemented"),
        ))
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_reader: R, _dictionary: &[u8]) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a decoder using a dictionary, returning the reader on error.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_with_dictionary(reader: R, _dictionary: &[u8]) -> Result<Self, (R, io::Error)> {
        Err((
            reader,
            io::Error::new(io::ErrorKind::Unsupported, "not implemented"),
        ))
    }
}

impl<'a, R: BufRead> Decoder<'a, R> {
    /// Creates a new decoder which employs the provided context for deserialization.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            phantom: std::marker::PhantomData,
        }
    }

    /// Sets this `Decoder` to stop after the first frame.
    ///
    /// Scaffold — not implemented yet.
    #[must_use]
    pub const fn single_frame(self) -> Self {
        self
    }

    /// Creates a new decoder, using an existing `DecoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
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
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a decoder using a prepared dictionary, returning the reader on error.
    ///
    /// Scaffold — not implemented yet.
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
        Err((
            reader,
            io::Error::new(io::ErrorKind::Unsupported, "not implemented"),
        ))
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

    /// Return the inner reader without consuming additional input.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Try to consume the remaining input from the current frame.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn finish_frame(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Return the inner `Read`.
    pub fn finish(mut self) -> R {
        let _ = self.finish_frame();
        self.into_inner()
    }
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
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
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
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_reader: R, _level: i32, _dictionary: &[u8]) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<'a, R: BufRead> Encoder<'a, R> {
    /// Creates a new encoder which employs the provided context for serialization.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            phantom: std::marker::PhantomData,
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
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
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
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Return the inner `Read`.
    pub fn finish(self) -> R {
        self.reader
    }
}
