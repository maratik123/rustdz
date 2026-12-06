//! Write-based `Write` interfaces for compressing and decompressing.

use std::io::{self, Write};

/// A writer-side encoder. Scaffold — not implemented yet.
pub struct Encoder<'a, W> {
    writer: W,
    phantom: std::marker::PhantomData<&'a ()>,
}

/// A writer-side decoder. Scaffold — not implemented yet.
pub struct Decoder<'a, W> {
    writer: W,
    phantom: std::marker::PhantomData<&'a ()>,
}

impl<W: Write> Encoder<'static, W> {
    /// Creates a new encoder.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(_writer: W, _level: i32) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<W: Write> Encoder<'_, W> {
    /// Acquire a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquire a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Finish the frame and return the inner writer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn finish(self) -> io::Result<W> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<W: Write> Decoder<'static, W> {
    /// Creates a new decoder.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(_writer: W) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<W: Write> Decoder<'_, W> {
    /// Acquire a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquire a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Return the inner writer without consuming additional input.
    pub fn into_inner(self) -> W {
        self.writer
    }

    /// Finish the frame and return the inner writer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn finish(self) -> io::Result<W> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}
