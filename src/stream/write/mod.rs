//! Write-based `Write` interfaces for compressing and decompressing.

use std::io::{self, Write};

use crate::compress::encode_frame;
use crate::dict::{DecoderDictionary, EncoderDictionary};
use crate::io_map::{map_error_code, unsupported, vec_with_capacity};

/// Reserved output buffer size (same as zstd-rs's `try_writer`).
const RESERVED_BUFFER_SIZE: usize = 32 * 1024;

/// A writer-side encoder.
pub struct Encoder<'a, W> {
    writer: W,
    level: i32,
    buffer: Vec<u8>,
    #[expect(dead_code, reason = "stored for Phase 3.3.2c wiring")]
    dictionary: Option<Vec<u8>>,
    phantom: std::marker::PhantomData<&'a ()>,
}

fn reserved_buffer() -> io::Result<Vec<u8>> {
    vec_with_capacity(RESERVED_BUFFER_SIZE)
}

/// A writer-side decoder. Scaffold — not implemented yet.
pub struct Decoder<'a, W> {
    writer: W,
    phantom: std::marker::PhantomData<&'a ()>,
}

/// A wrapper around an `Encoder<W>` that is intended to finish the stream on drop.
///
/// **Scaffold (Phase 3):** the `Drop` impl is a documented no-op — it does NOT finish
/// the stream and does NOT invoke the `on_finish` callback. The callback is stored but
/// never called. Do not rely on drop behavior until Phase 3.
pub struct AutoFinishEncoder<'a, W, F: FnMut(io::Result<W>) = Box<dyn Send + FnMut(io::Result<W>)>>
where
    W: Write,
{
    encoder: Encoder<'a, W>,
    on_finish: Option<F>,
}

/// A wrapper around a `Decoder<W>` that is intended to flush the stream on drop.
///
/// **Scaffold (Phase 3):** the `Drop` impl is a documented no-op — it does NOT flush
/// the stream and does NOT invoke the `on_flush` callback. The callback is stored but
/// never called. Do not rely on drop behavior until Phase 3.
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

/// **Scaffold (Phase 3):** no-op — does not finish the stream and does not invoke the
/// `on_finish` callback. Documented explicitly so callers do not mistake it for real
/// finishing behavior.
impl<W: Write, F: FnMut(io::Result<W>)> Drop for AutoFinishEncoder<'_, W, F> {
    fn drop(&mut self) {
        // No-op by design (scaffold). The callback is dropped, not invoked.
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

/// **Scaffold (Phase 3):** no-op — does not flush the stream and does not invoke the
/// `on_flush` callback. Documented explicitly so callers do not mistake it for real
/// flushing behavior.
impl<W: Write, F: FnMut(io::Result<()>)> Drop for AutoFlushDecoder<'_, W, F> {
    fn drop(&mut self) {
        // No-op by design (scaffold). The callback is dropped, not invoked.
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
    /// `level`: compression level (1-22). A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn new(writer: W, level: i32) -> io::Result<Self> {
        Self::with_dictionary(writer, level, &[])
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> io::Result<Self> {
        new_state(writer, level, Some(dictionary.to_vec()))
    }

    /// Creates a new encoder with a prefix it owns, as single-use dictionary.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_prefix<P>(writer: W, level: i32, prefix: P) -> io::Result<Self>
    where
        P: std::ops::Deref + Send + Sync + 'static,
        P::Target: AsRef<[u8]>,
    {
        new_state(writer, level, Some(prefix.as_ref().to_vec()))
    }
}

fn new_state<'a, W: Write>(
    writer: W,
    level: i32,
    dictionary: Option<Vec<u8>>,
) -> io::Result<Encoder<'a, W>> {
    Ok(Encoder {
        writer,
        level,
        buffer: reserved_buffer()?,
        dictionary,
        phantom: std::marker::PhantomData,
    })
}

impl<'a, W: Write> Encoder<'a, W> {
    /// Creates a new encoder from a prepared writer.
    pub const fn with_writer(writer: W) -> Self {
        Self {
            writer,
            level: 0,
            buffer: Vec::new(),
            dictionary: None,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new encoder from the given `Write` and raw encoder.
    ///
    /// `encoder` is not used yet — the raw stream encoder is not wired up until
    /// Phase 3.3.2b.
    pub const fn with_encoder(writer: W, _encoder: ()) -> Self {
        Self::with_writer(writer)
    }

    /// Creates an encoder that uses the provided context to compress a stream.
    ///
    /// `context` is not used yet — the raw stream context is not wired up until
    /// Phase 3.3.2b.
    pub const fn with_context(writer: W, _context: &mut ()) -> Self {
        Self::with_writer(writer)
    }

    /// Creates a new encoder, using an existing prepared `EncoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns `unsupported()` — the raw stream encoder (and prepared dictionary
    /// core) is not wired up until Phase 4.
    pub fn with_prepared_dictionary<'b>(
        _writer: W,
        _dictionary: &EncoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Creates a new encoder, using a ref prefix.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_ref_prefix<'b>(writer: W, level: i32, ref_prefix: &'b [u8]) -> io::Result<Self>
    where
        'b: 'a,
    {
        new_state(writer, level, Some(ref_prefix.to_vec()))
    }

    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// Scaffold — the wrapper's `Drop` is a documented no-op and the stream is NOT
    /// finished on drop (Phase 3).
    pub fn auto_finish(self) -> AutoFinishEncoder<'a, W> {
        AutoFinishEncoder {
            encoder: self,
            on_finish: None,
        }
    }

    /// Returns an encoder that is intended to finish the stream on drop.
    ///
    /// Scaffold — the wrapper's `Drop` is a documented no-op; the callback is stored
    /// but never invoked (Phase 3).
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
        Err(unsupported())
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
        Err((self, unsupported()))
    }

    /// Attempts to finish the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn do_finish(&mut self) -> io::Result<()> {
        Err(unsupported())
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
    }

    /// Sets the given zstd compression parameter.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_parameter<P>(&mut self, _parameter: P) -> io::Result<()> {
        Err(unsupported())
    }

    /// Sets the expected size of the input.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_pledged_src_size(&mut self, _size: Option<u64>) -> io::Result<()> {
        Err(unsupported())
    }

    /// Controls whether zstd should include a content checksum at the end of each frame.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_checksum(&mut self, _include_checksum: bool) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables multithreaded compression.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn multithread(&mut self, _n_workers: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables or disables storing of the dict id.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_dictid(&mut self, _include_dictid: bool) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables or disables storing of the contentsize.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_contentsize(&mut self, _include_contentsize: bool) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables or disables long-distance matching.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn long_distance_matching(&mut self, _long_distance_matching: bool) -> io::Result<()> {
        Err(unsupported())
    }

    /// Sets the target size for compressed blocks.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_target_cblock_size(&mut self, _target_size: Option<u32>) -> io::Result<()> {
        Err(unsupported())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn window_log(&mut self, _log_distance: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables or disables the magic bytes at the beginning of each frame.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_magicbytes(&mut self, _include_magicbytes: bool) -> io::Result<()> {
        Err(unsupported())
    }
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.buffer);
        let frame = encode_frame(&data, false, self.level).map_err(map_error_code)?;
        self.writer.write_all(&frame)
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
        Err(unsupported())
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_writer: W, _dictionary: &[u8]) -> io::Result<Self> {
        Err(unsupported())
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
        Err(unsupported())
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
        Err(unsupported())
    }

    /// Attempts to finish the stream.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn do_finish(&mut self) -> io::Result<()> {
        Err(unsupported())
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        0
    }

    /// Returns a wrapper around `self` that is intended to flush the stream on drop.
    ///
    /// Scaffold — the wrapper's `Drop` is a documented no-op and the stream is NOT
    /// flushed on drop (Phase 3).
    pub fn auto_flush(self) -> AutoFlushDecoder<'a, W> {
        AutoFlushDecoder {
            decoder: self,
            on_flush: None,
        }
    }

    /// Returns a decoder that is intended to flush the stream on drop.
    ///
    /// Scaffold — the wrapper's `Drop` is a documented no-op; the callback is stored
    /// but never invoked (Phase 3).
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
        Err(unsupported())
    }

    /// Sets the expected size of the input.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_pledged_src_size(&mut self, _size: Option<u64>) -> io::Result<()> {
        Err(unsupported())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn window_log_max(&mut self, _log_distance: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn include_magicbytes(&mut self, _include_magicbytes: bool) -> io::Result<()> {
        Err(unsupported())
    }
}

impl<W: Write> Write for Decoder<'_, W> {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(unsupported())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_new_ok() {
        let enc = Encoder::new(Vec::new(), 3).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_dictionary_ok() {
        let enc = Encoder::with_dictionary(Vec::new(), 3, b"dict").unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_prefix_ok() {
        let enc = Encoder::with_prefix(Vec::new(), 3, Vec::new()).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_ref_prefix_ok() {
        let prefix = b"prefix".to_vec();
        let enc = Encoder::with_ref_prefix(Vec::new(), 3, &prefix).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_writer_ok() {
        let mut buf = Vec::new();
        let enc = Encoder::with_writer(&mut buf);
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_encoder_ok() {
        let mut buf = Vec::new();
        let enc = Encoder::with_encoder(&mut buf, ());
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_context_ok() {
        let mut buf = Vec::new();
        let ctx = &mut ();
        let enc = Encoder::with_context(&mut buf, ctx);
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_get_mut_returns_underlying_writer() {
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.get_mut().push(0x01);
        drop(enc);
        assert_eq!(buf, vec![0x01]);
    }

    #[test]
    fn encoder_finish_returns_unsupported() {
        let mut buf = Vec::new();
        let enc = Encoder::with_writer(&mut buf);
        assert!(enc.finish().is_err());
    }

    #[test]
    fn encoder_do_finish_returns_unsupported() {
        let mut buf = Vec::new();
        let mut enc = Encoder::with_writer(&mut buf);
        let err = enc.do_finish().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn encoder_try_finish_returns_unsupported_and_returns_self() {
        let mut buf = Vec::new();
        let enc = Encoder::with_writer(&mut buf);
        let (_enc, err) = enc.try_finish().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn decoder_finish_returns_unsupported() {
        let mut buf = Vec::new();
        let dec = Decoder::with_writer(&mut buf);
        assert!(dec.finish().is_err());
    }

    #[test]
    fn decoder_do_finish_returns_unsupported() {
        let mut buf = Vec::new();
        let mut dec = Decoder::with_writer(&mut buf);
        let err = dec.do_finish().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn auto_finish_encoder_drop_does_not_invoke_callback() {
        use std::sync::{Arc, Mutex};
        let called = Arc::new(Mutex::new(false));
        let called2 = called.clone();
        let mut buf = Vec::new();
        let enc = Encoder::with_writer(&mut buf);
        let wrapper = enc.on_finish(move |_| *called2.lock().unwrap() = true);
        drop(wrapper);
        assert!(!*called.lock().unwrap());
    }

    #[test]
    fn auto_flush_decoder_drop_does_not_invoke_callback() {
        use std::sync::{Arc, Mutex};
        let called = Arc::new(Mutex::new(false));
        let called2 = called.clone();
        let mut buf = Vec::new();
        let dec = Decoder::with_writer(&mut buf);
        let wrapper = dec.on_flush(move |_| *called2.lock().unwrap() = true);
        drop(wrapper);
        assert!(!*called.lock().unwrap());
    }

    #[test]
    fn encoder_write_flush_round_trip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_recommended_input_size_nonzero() {
        assert!(Encoder::<io::Cursor<Vec<u8>>>::recommended_input_size() > 0);
    }
}
