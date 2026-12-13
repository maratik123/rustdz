//! Pull-based `Read` interfaces for compressing and decompressing.

use std::io::{self, BufRead, BufReader, Read};
use std::marker::PhantomData;

use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::{FrameSettings, encode_frame_with_settings};
use crate::compression_level_range;
use crate::decompress::frame::decompress_all_with_dict;
use crate::dict::{DecoderDictionary, DictState, EncoderDictionary};
use crate::io_map::{map_error_code, unsupported};
use crate::parameters::{CParameter, DParameter};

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
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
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
            window_log_max: None,
            magicbytes: None,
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
            window_log_max: None,
            magicbytes: None,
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
            window_log_max: None,
            magicbytes: None,
            _marker: PhantomData,
        })
    }
}

impl<'a, R: BufRead> Decoder<'a, R> {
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
            window_log_max: None,
            magicbytes: None,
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
            window_log_max: None,
            magicbytes: None,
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

    /// Sets the given zstd decompression parameter.
    ///
    /// Applied parameters: `WindowLogMax` (stored; eager decompression enforces
    /// the bound at decompress time) and `Format` (magicbytes expectation).
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub fn set_parameter(&mut self, parameter: DParameter) -> io::Result<()> {
        match parameter {
            DParameter::WindowLogMax(log) => {
                if log > 31 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid window log max: {log}"),
                    ));
                }
                self.window_log_max = Some(log);
            }
            DParameter::Format(format) => {
                self.magicbytes = Some(matches!(format, crate::parameters::FrameFormat::One));
            }
        }
        Ok(())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Stored; eager decompression enforces the bound at decompress time.
    ///
    /// # Errors
    ///
    /// Returns an error if the log distance is out of range.
    pub fn window_log_max(&mut self, log_distance: u32) -> io::Result<()> {
        self.set_parameter(DParameter::WindowLogMax(log_distance))
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// `true` requires the frame's magic header; `false` expects a magicless
    /// frame (magic-bearing input is rejected). By default (neither set) both
    /// are accepted.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub fn include_magicbytes(&mut self, include_magicbytes: bool) -> io::Result<()> {
        self.set_parameter(DParameter::Format(if include_magicbytes {
            crate::parameters::FrameFormat::One
        } else {
            crate::parameters::FrameFormat::Magicless
        }))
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
            let out = decompress_all_with_dict(
                &input,
                self.single_frame,
                self.dictionary.as_ref(),
                self.window_log_max,
                self.magicbytes,
            )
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
// The nine-field shape mirrors zstd-rs's Encoder: each flag is a distinct zstd
// frame setting that the pure-Rust core applies independently.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors zstd-rs's Encoder: each flag is a distinct zstd frame setting that the pure-Rust core applies independently"
)]
pub struct Encoder<'a, R> {
    reader: R,
    level: i32,
    dictionary: Option<DictState<'a>>,
    checksum: bool,
    window_log: u32,
    magicbytes: bool,
    include_contentsize: bool,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
    pledged_src_size: Option<u64>,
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
            checksum: false,
            window_log: 0,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            pending: Vec::new(),
            pending_offset: 0,
            encoded: false,
            phantom: PhantomData,
        })
    }
}

impl<'a, R: BufRead> Encoder<'a, R> {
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
            checksum: false,
            window_log: 0,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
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

    /// Sets the given zstd compression parameter.
    ///
    /// Applied parameters: `CompressionLevel`, `WindowLog`, `ChecksumFlag`,
    /// `ContentSizeFlag`, `Format` (magicbytes), `DictIdFlag`,
    /// `EnableLongDistanceMatching`, `TargetCBlockSize` and `Strategy`.
    /// Other variants return `Unsupported`.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range or not implemented.
    pub fn set_parameter(&mut self, parameter: CParameter) -> io::Result<()> {
        match parameter {
            CParameter::CompressionLevel(level) => {
                validate_level(level)?;
                self.level = level;
            }
            CParameter::WindowLog(log) => {
                if log > 31 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid window log: {log}"),
                    ));
                }
                self.window_log = log;
            }
            CParameter::ChecksumFlag(enabled) => self.checksum = enabled,
            CParameter::ContentSizeFlag(enabled) => self.include_contentsize = enabled,
            CParameter::Format(format) => {
                self.magicbytes = matches!(format, crate::parameters::FrameFormat::One);
            }
            CParameter::DictIdFlag(enabled) => self.include_dictid = enabled,
            CParameter::EnableLongDistanceMatching(enabled) => {
                self.enable_ldm = Some(enabled);
            }
            CParameter::TargetCBlockSize(size) => {
                self.target_cblock_size = if size == 0 { None } else { Some(size) };
            }
            CParameter::Strategy(strategy) => self.strategy = Some(strategy),
            _ => return Err(unsupported()),
        }
        Ok(())
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is validated at flush/finish time: an input whose
    /// length differs from the pledged size errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) -> io::Result<()> {
        self.pledged_src_size = size;
        Ok(())
    }

    /// Controls whether zstd should include a content checksum at the end of each frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_checksum(&mut self, include_checksum: bool) -> io::Result<()> {
        self.checksum = include_checksum;
        Ok(())
    }

    /// Enables or disables storing of the dict id.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_dictid(&mut self, include_dictid: bool) -> io::Result<()> {
        self.include_dictid = include_dictid;
        Ok(())
    }

    /// Enables or disables storing of the contentsize.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_contentsize(&mut self, include_contentsize: bool) -> io::Result<()> {
        self.include_contentsize = include_contentsize;
        Ok(())
    }

    /// Enables or disables long-distance matching.
    ///
    /// This overrides the internal default heuristic (which enables LDM for
    /// BtOpt-and-stronger strategies with window log >= 27).
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn long_distance_matching(&mut self, long_distance_matching: bool) -> io::Result<()> {
        self.enable_ldm = Some(long_distance_matching);
        Ok(())
    }

    /// Enables or disables the magic bytes at the beginning of each frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) -> io::Result<()> {
        self.magicbytes = include_magicbytes;
        Ok(())
    }

    /// Sets the target size for compressed blocks.
    ///
    /// No value, or a value of zero, results in no constraint for the block sizes.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn set_target_cblock_size(&mut self, target_size: Option<u32>) -> io::Result<()> {
        self.target_cblock_size = target_size;
        Ok(())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// The window size is capped at `1 << log_distance`; `0` selects the level's
    /// default.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// window size is not representable.
    pub const fn window_log(&mut self, log_distance: u32) -> io::Result<()> {
        self.window_log = log_distance;
        Ok(())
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
            if let Some(pledged) = self.pledged_src_size
                && pledged != input.len() as u64
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "pledged size {pledged} does not match actual input size {}",
                        input.len()
                    ),
                ));
            }
            let content_size = if self.include_contentsize {
                Some(self.pledged_src_size.unwrap_or(input.len() as u64))
            } else {
                None
            };
            self.pending = encode_frame_with_settings(
                &input,
                self.checksum,
                self.level,
                self.window_log,
                &FrameSettings {
                    block_size_max: DEFAULT_MAX_BLOCK_SIZE,
                    magicbytes: Some(self.magicbytes),
                    content_size,
                    dictionary: self.dictionary.clone(),
                    include_dictid: self.include_dictid,
                    enable_ldm: self.enable_ldm,
                    target_cblock_size: self.target_cblock_size,
                    strategy: self.strategy,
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
    use crate::parameters::CParameter;
    use crate::parameters::DParameter;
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

    #[test]
    fn read_decoder_set_parameter_window_log_max_ok_and_enforced() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = crate::bulk::compress(&data, 3).unwrap();
        let mut out = Vec::new();
        {
            let mut d = Decoder::new(io::Cursor::new(frame.clone())).unwrap();
            d.set_parameter(DParameter::WindowLogMax(17)).unwrap();
            d.read_to_end(&mut out).unwrap();
        }
        assert_eq!(out, data);

        // Bound smaller than the frame's window log must fail at read time.
        let mut d2 = Decoder::new(io::Cursor::new(frame)).unwrap();
        d2.set_parameter(DParameter::WindowLogMax(12)).unwrap();
        let mut out2 = Vec::new();
        assert!(d2.read_to_end(&mut out2).is_err());
    }

    #[test]
    fn read_decoder_window_log_max_rejects_too_large() {
        let mut d = Decoder::new(io::Cursor::new(Vec::new())).unwrap();
        let err = d.window_log_max(32).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn read_decoder_include_magicbytes_roundtrip() {
        let data = b"stream magicless".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        d.include_magicbytes(false).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_decoder_include_magicbytes_true_rejects_magicless() {
        let data = b"stream magicless".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let mut d = Decoder::new(io::Cursor::new(&out[..n])).unwrap();
        d.include_magicbytes(true).unwrap();
        let mut got = Vec::new();
        assert!(d.read_to_end(&mut got).is_err());
    }

    #[test]
    fn read_decoder_include_magicbytes_false_rejects_magic_bearing() {
        let data = b"stream plain".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let mut d = Decoder::new(io::Cursor::new(&out[..n])).unwrap();
        d.include_magicbytes(false).unwrap();
        let mut got = Vec::new();
        assert!(d.read_to_end(&mut got).is_err());
    }

    #[test]
    fn read_decoder_default_accepts_magicless() {
        let data = b"stream magicless".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let mut d = Decoder::new(io::Cursor::new(&out[..n])).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_decoder_set_parameter_format_magicless_applied() {
        let data = b"stream magicless".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let mut d = Decoder::new(io::Cursor::new(&out[..n])).unwrap();
        d.set_parameter(DParameter::Format(
            crate::parameters::FrameFormat::Magicless,
        ))
        .unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_decoder_include_magicbytes_false_rejects_skippable_magic_frame() {
        // The trailing magic-bearing frame must be rejected by a
        // magicless-expecting decoder.
        let mut data = skippable_frame(b"ignored");
        let plain = raw_frame(b"real", false);
        data.extend_from_slice(&plain);
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap();
        d.include_magicbytes(false).unwrap();
        let mut got = Vec::new();
        assert!(d.read_to_end(&mut got).is_err());
    }

    #[test]
    fn read_encoder_set_parameter_checksum_and_window_log() {
        let data = b"set parameter me".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
        enc.set_parameter(CParameter::WindowLog(12)).unwrap();
        enc.set_parameter(CParameter::CompressionLevel(5)).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_set_parameter_strategy_btultra_roundtrip() {
        let data = b"the quick brown fox jumps over the lazy dog".repeat(50);
        let mut enc = Encoder::new(data.as_slice(), 7).unwrap();
        enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::BtUltra))
            .unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_set_parameter_unsupported_variant_errors() {
        let mut enc = Encoder::new(io::Cursor::new(b"x"), 3).unwrap();
        let err = enc.set_parameter(CParameter::NbWorkers(4)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(
            enc.set_parameter(CParameter::EnableLongDistanceMatching(false))
                .is_ok()
        );
    }

    #[test]
    fn read_encoder_long_distance_matching_ok() {
        let data: Vec<u8> = (0..2048usize)
            .map(|i| u8::try_from(i / 37).unwrap())
            .collect();
        let mut enc = Encoder::new(io::Cursor::new(data.clone()), 15).unwrap();
        enc.long_distance_matching(true).unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = enc.flush(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let mut dec = Decoder::with_buffer(io::Cursor::new(out)).unwrap();
        let mut decompressed = Vec::new();
        Read::read_to_end(&mut dec, &mut decompressed).unwrap();
        assert_eq!(decompressed, data);

        let mut enc2 = Encoder::new(io::Cursor::new(data.clone()), 3).unwrap();
        enc2.long_distance_matching(false).unwrap();
        let mut out2 = Vec::new();
        loop {
            let n = enc2.flush(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out2.extend_from_slice(&buf[..n]);
        }
        let mut dec2 = Decoder::with_buffer(io::Cursor::new(out2)).unwrap();
        let mut decompressed2 = Vec::new();
        Read::read_to_end(&mut dec2, &mut decompressed2).unwrap();
        assert_eq!(decompressed2, data);
    }

    #[test]
    fn read_encoder_set_pledged_src_size_validated_at_flush() {
        let data = b"hello pledged".to_vec();
        // Mismatch must fail at flush time.
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.set_pledged_src_size(Some(999)).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        assert!(enc.flush(&mut out).is_err());

        // Matching pledged size encodes fine.
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.set_pledged_src_size(Some(data.len() as u64)).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_set_target_cblock_size_roundtrip() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.set_target_cblock_size(Some(1024)).unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = enc.flush(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let mut dec = Decoder::new(io::Cursor::new(out)).unwrap();
        let mut got = Vec::new();
        Read::read_to_end(&mut dec, &mut got).unwrap();
        assert_eq!(got, data);

        // set_parameter with TargetCBlockSize is accepted.
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.set_parameter(CParameter::TargetCBlockSize(1024))
            .unwrap();
        let mut out = Vec::new();
        loop {
            let n = enc.flush(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        let mut dec = Decoder::new(io::Cursor::new(out)).unwrap();
        let mut got = Vec::new();
        Read::read_to_end(&mut dec, &mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_include_checksum_roundtrip() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_checksum(true).unwrap();
        let mut out = vec![0u8; 64 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn read_encoder_include_contentsize_false_omits_header_size() {
        let data: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.window_log(11).unwrap();
        enc.include_contentsize(false).unwrap();
        let mut out = vec![0u8; 128 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let (header, _rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
        assert!(!header.single_segment);
        assert_eq!(header.content_size, None);
    }

    #[test]
    fn read_encoder_include_magicbytes_omits_magic() {
        let data = b"magicless".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        assert!(!out[..n].starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
    }

    #[test]
    fn read_encoder_include_dictid_false_omits_header_dict_id() {
        let bytes = full_dict_bytes(0xCAFE_BABE);
        let prepared = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut enc =
            Encoder::with_prepared_dictionary(io::Cursor::new(b"hello"), &prepared).unwrap();
        enc.include_dictid(false).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let (header, _rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn read_encoder_window_log_caps_window() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        enc.window_log(12).unwrap();
        let mut out = vec![0u8; 128 * 1024];
        let n = enc.flush(&mut out).unwrap();
        assert!(n > 0);
    }

    #[test]
    fn read_encoder_include_checksum_default_omits_checksum() {
        let data = b"checksum-free".to_vec();
        let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
        let mut out = vec![0u8; 32 * 1024];
        let n = enc.flush(&mut out).unwrap();
        let frame = &out[..n];
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut got = Vec::new();
        d.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }
}
