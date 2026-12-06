//! Write-based `Write` interfaces for compressing and decompressing.

use std::io::{self, Write};

use crate::dict::{DecoderDictionary, EncoderDictionary};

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

/// A wrapper around an `Encoder<W>` that finishes the stream on drop.
///
/// Scaffold — the drop behavior does not finish the stream yet.
pub struct AutoFinishEncoder<'a, W, F: FnMut(io::Result<W>) = Box<dyn Send + FnMut(io::Result<W>)>>
where
    W: Write,
{
    encoder: Encoder<'a, W>,
    on_finish: Option<F>,
}

/// A wrapper around a `Decoder<W>` that flushes the stream on drop.
///
/// Scaffold — the drop behavior does not flush the stream yet.
pub struct AutoFlushDecoder<'a, W, F: FnMut(io::Result<()>) = Box<dyn Send + FnMut(io::Result<()>)>>
where
    W: Write,
{
    decoder: Decoder<'a, W>,
    on_flush: Option<F>,
}

impl<W: Write, F: FnMut(io::Result<W>)> AutoFinishEncoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        self.encoder.get_ref()
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        self.encoder.get_mut()
    }
}

impl<W: Write, F: FnMut(io::Result<()>)> AutoFlushDecoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        self.decoder.get_ref()
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        self.decoder.get_mut()
    }
}

impl<W: Write, F: FnMut(io::Result<W>)> Drop for AutoFinishEncoder<'_, W, F> {
    fn drop(&mut self) {
        // Scaffold: does not finish the stream yet.
        let _ = self.on_finish.take();
    }
}

impl<W: Write, F: FnMut(io::Result<W>)> Write for AutoFinishEncoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.encoder.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.encoder.flush()
    }
}

impl<W: Write, F: FnMut(io::Result<()>)> Drop for AutoFlushDecoder<'_, W, F> {
    fn drop(&mut self) {
        // Scaffold: does not flush the stream yet.
        let _ = self.on_flush.take();
    }
}

impl<W: Write, F: FnMut(io::Result<()>)> Write for AutoFlushDecoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.decoder.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.decoder.flush()
    }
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

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_writer: W, _level: i32, _dictionary: &[u8]) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a new encoder with a prefix it owns, as single-use dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prefix<P>(_writer: W, _level: i32, _prefix: P) -> io::Result<Self>
    where
        P: std::ops::Deref + Send + Sync + 'static,
        P::Target: AsRef<[u8]>,
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<'a, W: Write> Encoder<'a, W> {
    /// Creates a new encoder from a prepared writer.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_writer(writer: W) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new encoder from the given `Write` and raw encoder.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_encoder(writer: W, _encoder: ()) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates an encoder that uses the provided context to compress a stream.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_context(writer: W, _context: &mut ()) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new encoder, using an existing prepared `EncoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(
        _writer: W,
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

    /// Creates a new encoder, using a ref prefix.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_ref_prefix<'b>(_writer: W, _level: i32, _ref_prefix: &'b [u8]) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Returns a wrapper around `self` that will finish the stream on drop.
    ///
    /// Scaffold — not implemented yet.
    pub fn auto_finish(self) -> AutoFinishEncoder<'a, W> {
        AutoFinishEncoder {
            encoder: self,
            on_finish: None,
        }
    }

    /// Returns an encoder that will finish the stream on drop.
    ///
    /// Scaffold — not implemented yet.
    pub const fn on_finish<F: FnMut(io::Result<W>)>(self, f: F) -> AutoFinishEncoder<'a, W, F> {
        AutoFinishEncoder {
            encoder: self,
            on_finish: Some(f),
        }
    }

    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// **Required**: Finishes the stream.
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

    /// **Required**: Attempts to finish the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn try_finish(mut self) -> Result<W, (Self, io::Error)> {
        let _ = self.do_finish();
        Err((
            self,
            io::Error::new(io::ErrorKind::Unsupported, "not implemented"),
        ))
    }

    /// Attempts to finish the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn do_finish(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        0
    }

    /// Sets the given zstd compression parameter.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_parameter<P>(&mut self, _parameter: P) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Sets the expected size of the input.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_pledged_src_size(&mut self, _size: Option<u64>) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Controls whether zstd should include a content checksum at the end of each frame.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_checksum(&mut self, _include_checksum: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables multithreaded compression.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn multithread(&mut self, _n_workers: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables or disables storing of the dict id.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_dictid(&mut self, _include_dictid: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables or disables storing of the contentsize.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_contentsize(&mut self, _include_contentsize: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables or disables long-distance matching.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn long_distance_matching(&mut self, _long_distance_matching: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Sets the target size for compressed blocks.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_target_cblock_size(&mut self, _target_size: Option<u32>) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn window_log(&mut self, _log_distance: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables or disables the magic bytes at the beginning of each frame.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_magicbytes(&mut self, _include_magicbytes: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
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

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_writer: W, _dictionary: &[u8]) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<'a, W: Write> Decoder<'a, W> {
    /// Creates a new decoder around the given prepared writer.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_writer(writer: W) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new decoder around the given `Write` and raw decoder.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_decoder(writer: W, _decoder: ()) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a decoder that uses the provided context to decompress a stream.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_context(writer: W, _context: &mut ()) -> Self {
        Self {
            writer,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new decoder, using an existing prepared `DecoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(
        _writer: W,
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

    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Returns the inner `Write`.
    pub fn into_inner(self) -> W {
        self.writer
    }

    /// Finishes the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn finish(mut self) -> io::Result<W> {
        let _ = self.do_finish();
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Attempts to finish the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn do_finish(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        0
    }

    /// Returns a wrapper around `self` that will flush the stream on drop.
    ///
    /// Scaffold — not implemented yet.
    pub fn auto_flush(self) -> AutoFlushDecoder<'a, W> {
        AutoFlushDecoder {
            decoder: self,
            on_flush: None,
        }
    }

    /// Returns a decoder that will flush the stream on drop.
    ///
    /// Scaffold — not implemented yet.
    pub const fn on_flush<F: FnMut(io::Result<()>)>(self, f: F) -> AutoFlushDecoder<'a, W, F> {
        AutoFlushDecoder {
            decoder: self,
            on_flush: Some(f),
        }
    }

    /// Sets the given zstd decompression parameter.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_parameter<P>(&mut self, _parameter: P) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Sets the expected size of the input.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_pledged_src_size(&mut self, _size: Option<u64>) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn window_log_max(&mut self, _log_distance: u32) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_magicbytes(&mut self, _include_magicbytes: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<W: Write> Write for Decoder<'_, W> {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}
