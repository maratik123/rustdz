//! Pull-based `Read` interfaces for compressing and decompressing.

use std::io::{self, BufRead, BufReader, Read};
use std::marker::PhantomData;

use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::{FrameSettings, encode_frame_with_settings};
use crate::compression_level_range;
use crate::decompress::frame::decompress_all_with_dict;
use crate::dict::{DecoderDictionary, DictState, EncoderDictionary};
use crate::io_map::map_error_code;

/// Input buffer size used by `Decoder::new`.
const IN_BUFFER_SIZE: usize = 128 * 1024;

/// Recommended output buffer size.
const OUTPUT_BUFFER_SIZE: usize = 128 * 1024;

fn validate_raw_dictionary(dictionary: &[u8]) -> io::Result<()> {
    EncoderDictionary::try_new(dictionary, 0).map(|_| ())
}

fn validate_level(level: i32) -> io::Result<()> {
    if !compression_level_range().contains(&level) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid compression level: {level}"),
        ));
    }
    Ok(())
}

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
    dictionary: Option<DictState<'a>>,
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
            dictionary: None,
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
            dictionary: None,
            _marker: PhantomData,
        })
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> io::Result<Self> {
        Self::try_with_dictionary(reader, dictionary).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a dictionary, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn try_with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, (R, io::Error)> {
        if let Err(error) = validate_raw_dictionary(dictionary) {
            return Err((reader, error));
        }
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            dictionary: Some(DictState::RawOwned(dictionary.to_vec())),
            _marker: PhantomData,
        })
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
            dictionary: None,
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
    /// The dictionary must be the same one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded (it is already validated).
    pub fn with_prepared_dictionary<'b>(
        reader: R,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Self::try_with_prepared_dictionary(reader, dictionary).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a prepared dictionary, returning the reader on error.
    ///
    /// The dictionary must be the same one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded (it is already validated).
    pub const fn try_with_prepared_dictionary<'b>(
        reader: R,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            dictionary: Some(DictState::DecoderPrepared(dictionary)),
            _marker: PhantomData,
        })
    }

    /// Creates a new decoder, using a ref prefix.
    ///
    /// The prefix must be the same one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_ref_prefix<'b>(reader: R, ref_prefix: &'b [u8]) -> io::Result<Self>
    where
        'b: 'a,
    {
        Self::try_with_ref_prefix(reader, ref_prefix).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a reference prefix, returning the reader on error.
    ///
    /// The prefix must be the same one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn try_with_ref_prefix<'b>(reader: R, ref_prefix: &'b [u8]) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        if let Err(error) = validate_raw_dictionary(ref_prefix) {
            return Err((reader, error));
        }
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            dictionary: Some(DictState::RawOwned(ref_prefix.to_vec())),
            _marker: PhantomData,
        })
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
            let out =
                decompress_all_with_dict(&input, self.single_frame, self.dictionary.as_ref(), None)
                    .map_err(map_error_code)?;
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
/// Eager read-all: the whole input is read into memory and compressed on the
/// first `flush` call, then served from the compressed buffer. True streaming
/// lands in Phase 5.
pub struct Encoder<'a, R> {
    reader: R,
    level: i32,
    dictionary: Option<DictState<'a>>,
    pending: Vec<u8>,
    pending_offset: usize,
    encoded: bool,
    phantom: PhantomData<&'a ()>,
}

impl<R: Read> Encoder<'static, BufReader<R>> {
    /// Creates a new encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is invalid or the dictionary cannot be loaded.
    pub fn new(reader: R, level: i32) -> io::Result<Self> {
        let buffer_size = IN_BUFFER_SIZE;
        Self::with_buffer(BufReader::with_capacity(buffer_size, reader), level)
    }
}

impl<R: BufRead> Encoder<'static, R> {
    /// Creates a new encoder around a `BufRead`.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is invalid or the dictionary cannot be loaded.
    pub fn with_buffer(reader: R, level: i32) -> io::Result<Self> {
        Self::with_dictionary(reader, level, &[])
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is invalid or the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, level: i32, dictionary: &[u8]) -> io::Result<Self> {
        validate_level(level)?;
        validate_raw_dictionary(dictionary)?;
        Ok(Self {
            reader,
            level,
            dictionary: if dictionary.is_empty() {
                None
            } else {
                Some(DictState::RawOwned(dictionary.to_vec()))
            },
            pending: Vec::new(),
            pending_offset: 0,
            encoded: false,
            phantom: PhantomData,
        })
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
            level: 0,
            dictionary: None,
            pending: Vec::new(),
            pending_offset: 0,
            encoded: false,
            phantom: PhantomData,
        }
    }

    /// Creates a new encoder, using an existing `EncoderDictionary`.
    ///
    /// The dictionary must be the same as the one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the prepared dictionary's level is invalid.
    pub fn with_prepared_dictionary<'b>(
        reader: R,
        dictionary: &'a EncoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        Ok(Self {
            reader,
            level: dictionary.level(),
            dictionary: Some(DictState::Prepared(dictionary)),
            pending: Vec::new(),
            pending_offset: 0,
            encoded: false,
            phantom: PhantomData,
        })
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

    /// Flush any internal buffer.
    ///
    /// On the first call the whole remaining input is read and compressed into
    /// memory, then output is served slice by slice. After the output is
    /// fully served, subsequent flushes return 0.
    ///
    /// # Errors
    ///
    /// Returns an error if the input cannot be read or the frame cannot be emitted.
    pub fn flush(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.encoded {
            // Eager read-all: read the whole input and encode it once.
            let mut input = Vec::new();
            self.reader.read_to_end(&mut input)?;
            self.pending = encode_frame_with_settings(
                &input,
                false,
                self.level,
                0,
                &FrameSettings {
                    block_size_max: DEFAULT_MAX_BLOCK_SIZE,
                    magicbytes: true,
                    content_size: Some(input.len() as u64),
                    dictionary: self.dictionary.clone(),
                    include_dictid: true,
                },
            )
            .map_err(map_error_code)?;
            self.pending_offset = 0;
            self.encoded = true;
        }
        let remaining = self.pending.len() - self.pending_offset;
        let n = remaining.min(out.len());
        out[..n].copy_from_slice(&self.pending[self.pending_offset..self.pending_offset + n]);
        self.pending_offset += n;
        Ok(n)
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

    fn full_dict_bytes(dict_id: u32) -> Vec<u8> {
        crate::dict::valid_full_dict(dict_id, b"some full-dictionary content shared by the data")
    }

    fn encode_with_write_encoder<W: io::Write>(
        writer: &mut W,
        level: i32,
        dict: &[u8],
        data: &[u8],
    ) -> io::Result<()> {
        use std::io::Write as _;
        let mut enc = crate::stream::write::Encoder::with_dictionary(writer, level, dict)?;
        enc.write_all(data)?;
        enc.finish()?;
        Ok(())
    }

    #[test]
    fn with_dictionary_round_trip_smoke() {
        use std::io::Read as _;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut buf = Vec::new();
        encode_with_write_encoder(&mut buf, 3, dict, data).unwrap();
        let mut d = Decoder::with_dictionary(io::Cursor::new(buf), dict).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn try_with_dictionary_round_trip_smoke() {
        use std::io::Read as _;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut buf = Vec::new();
        encode_with_write_encoder(&mut buf, 3, dict, data).unwrap();
        let mut d = Decoder::try_with_dictionary(io::Cursor::new(buf), dict)
            .map_err(|(_, err)| err)
            .unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn try_with_dictionary_returns_reader_on_corrupt_dict() {
        let corrupt = vec![0x37, 0xA4, 0x30, 0xEC];
        let (reader, err) =
            match Decoder::try_with_dictionary(io::Cursor::new(Vec::new()), &corrupt) {
                Ok(_) => panic!("corrupt dict must error"),
                Err((reader, err)) => (reader, err),
            };
        assert!(err.to_string().contains("dictionary"));
        assert_eq!(reader.position(), 0);
    }

    #[test]
    fn with_prepared_dictionary_round_trip_smoke() {
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        use std::io::{Read as _, Write as _};
        let bytes = full_dict_bytes(0xCAFE_BABE);
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let dec_dict = DecoderDictionary::try_copy(&bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_prepared_dictionary(&mut buf, &enc_dict)
                    .unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decoder::with_prepared_dictionary(io::Cursor::new(buf), &dec_dict).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn try_with_prepared_dictionary_round_trip_smoke() {
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        use std::io::{Read as _, Write as _};
        let bytes = full_dict_bytes(0xCAFE_BABE);
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let dec_dict = DecoderDictionary::try_copy(&bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_prepared_dictionary(&mut buf, &enc_dict)
                    .unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decoder::try_with_prepared_dictionary(io::Cursor::new(buf), &dec_dict)
            .map_err(|(_, err)| err)
            .unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn dict_id_mismatch_at_read_decompression_errors() {
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        use std::io::{Read as _, Write as _};
        let right = full_dict_bytes(0xCAFE_BABE);
        let mut wrong_bytes = right.clone();
        wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        let enc_dict = EncoderDictionary::try_copy(&right, 3).unwrap();
        let wrong_dec_dict = DecoderDictionary::try_copy(&wrong_bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_prepared_dictionary(&mut buf, &enc_dict)
                    .unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d =
            Decoder::with_prepared_dictionary(io::Cursor::new(buf), &wrong_dec_dict).unwrap();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn with_ref_prefix_round_trip_smoke() {
        use std::io::{Read as _, Write as _};
        let prefix = b"some ref prefix that appears in the data too";
        let data = b"some ref prefix that appears in the data too";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_ref_prefix(&mut buf, 3, prefix).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decoder::with_ref_prefix(io::Cursor::new(buf), prefix).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn try_with_ref_prefix_round_trip_smoke() {
        use std::io::{Read as _, Write as _};
        let prefix = b"some ref prefix that appears in the data too";
        let data = b"some ref prefix that appears in the data too";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_ref_prefix(&mut buf, 3, prefix).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decoder::try_with_ref_prefix(io::Cursor::new(buf), prefix)
            .map_err(|(_, err)| err)
            .unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn raw_dict_round_trip_unit() {
        use std::io::{Read as _, Write as _};
        let dict = b"abc some dictionary";
        let data = b"abc some dictionary abc some dictionary";
        let mut buf = Vec::new();
        {
            let mut enc =
                crate::stream::write::Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decoder::with_dictionary(io::Cursor::new(buf), dict).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn read_side_encoder_with_dictionary_and_prepared_ok() {
        use crate::dict::EncoderDictionary;
        let _enc = Encoder::with_dictionary(io::Cursor::new(Vec::new()), 3, b"dict").unwrap();
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let prepared = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let _enc =
            Encoder::with_prepared_dictionary(io::Cursor::new(Vec::new()), &prepared).unwrap();
    }

    #[test]
    fn read_side_encoder_with_dictionary_rejects_corrupt_dict() {
        let corrupt = vec![0x37, 0xA4, 0x30, 0xEC];
        assert!(Encoder::with_dictionary(io::Cursor::new(Vec::new()), 3, &corrupt).is_err());
    }

    #[test]
    fn read_side_encoder_rejects_invalid_level() {
        assert!(Encoder::with_dictionary(io::Cursor::new(Vec::new()), 99, b"dict").is_err());
    }

    #[test]
    fn read_encoder_flush_round_trip() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        assert!(n > 0);
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_flush_serving_across_calls() {
        let data = b"hello world, hello again".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        let mut out = vec![0u8; 1];
        let n = enc.flush(&mut out).unwrap();
        assert_eq!(n, 1);
        let mut more = Vec::new();
        let mut out2 = vec![0u8; 64 * 1024];
        loop {
            let n = enc.flush(&mut out2).unwrap();
            if n == 0 {
                break;
            }
            more.extend_from_slice(&out2[..n]);
        }
        // the first byte plus everything after
        let mut frame = vec![out[0]];
        frame.extend_from_slice(&more);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_finish_returns_reader() {
        let data = b"some bytes".to_vec();
        let enc = Encoder::new(data.as_slice(), 3).unwrap();
        let reader = enc.finish();
        let _ = reader;
    }
}
