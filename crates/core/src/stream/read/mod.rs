//! Pull-based `Read` interfaces for compressing and decompressing.

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, Read};

use crate::cancel::NeverCancelled;
use crate::compress::{FrameCoreInput, dict_content_size, encode_frame_into_out};
use crate::decompress::frame::{
    DecoderPipeline, decompress_all_with_dict_into_workspace, window_log_max_bytes,
};
use crate::dict::{DecoderDictionary, DictState, EncoderDictionary, validate};
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters::{DParameter, validate_level};
pub use crate::stream::EncoderParamsView;
use crate::stream::{FrameSettingsSource, check_pledged_size, make_frame_settings};
use crate::workspace::{CompressWorkspace, DecompressWorkspace};
use std::num::NonZeroU8;
use std::num::NonZeroU32;

/// Input buffer size used by `Decoder::new`.
const IN_BUFFER_SIZE: usize = 128 * 1024;

/// Recommended output buffer size.
const OUTPUT_BUFFER_SIZE: usize = 128 * 1024;

/// Progression state for `Decoder`: whether the eager decompression has run
/// and whether the output has been fully served.
struct DecodeState {
    decoded: bool,
    frame_complete: bool,
}

/// Shared constructor state for `Decoder`: all fields that do not require
/// runtime allocation, with the given `reader` and `dictionary`.
const fn decoder_base<R: BufRead>(reader: R, dictionary: Option<DictState<'_>>) -> Decoder<'_, R> {
    Decoder {
        reader,
        single_frame: false,
        output: Vec::new(),
        workspace: DecompressWorkspace::new(),
        state: DecodeState {
            decoded: false,
            frame_complete: false,
        },
        pos: 0,
        dictionary,
        window_log_max: Some(crate::stream::WINDOWLOG_LIMIT_DEFAULT),
        magicbytes: None,
        stable_out_buffer: false,
        max_block_size: 0,
    }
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
    output: Vec<u8>,
    workspace: DecompressWorkspace,
    state: DecodeState,
    pos: usize,
    dictionary: Option<DictState<'a>>,
    window_log_max: Option<NonZeroU8>,
    magicbytes: Option<bool>,
    stable_out_buffer: bool,
    max_block_size: u32,
}

impl<R: Read> Decoder<'static, BufReader<R>> {
    /// Creates a new decoder.
    pub fn new(reader: R) -> Self {
        decoder_base(BufReader::with_capacity(IN_BUFFER_SIZE, reader), None)
    }
}

impl<R: BufRead> Decoder<'static, R> {
    /// Creates a new decoder around a `BufRead`.
    pub const fn with_buffer(reader: R) -> Self {
        decoder_base(reader, None)
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, Error> {
        Self::try_with_dictionary(reader, dictionary).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a dictionary, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn try_with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, (R, Error)> {
        if let Err(error) = validate(dictionary) {
            return Err((reader, error));
        }
        Ok(decoder_base(
            reader,
            Some(DictState::Raw(Cow::Owned(dictionary.to_owned()))),
        ))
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
    pub const fn with_prepared_dictionary<'b>(
        reader: R,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> Self
    where
        'b: 'a,
    {
        decoder_base(reader, Some(DictState::DecoderPrepared(dictionary)))
    }

    /// Creates a new decoder, using a ref prefix.
    ///
    /// The prefix must be the same one used during compression.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_ref_prefix<'b>(reader: R, ref_prefix: &'b [u8]) -> Result<Self, Error>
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
    pub fn try_with_ref_prefix<'b>(reader: R, ref_prefix: &'b [u8]) -> Result<Self, (R, Error)>
    where
        'b: 'a,
    {
        if let Err(error) = validate(ref_prefix) {
            return Err((reader, error));
        }
        Ok(decoder_base(
            reader,
            Some(DictState::Raw(Cow::Owned(ref_prefix.to_owned()))),
        ))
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
    /// the bound at decompress time), `MaxBlockSize` (stored; enforced at
    /// decompress time) and `Format` (magicbytes expectation).
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub const fn set_parameter(&mut self, parameter: DParameter) -> Result<(), Error> {
        crate::stream::apply_dparam_to(
            &mut self.window_log_max,
            &mut self.magicbytes,
            &mut self.stable_out_buffer,
            &mut self.max_block_size,
            parameter,
        )
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Stored; enforcement happens at decompress time.
    ///
    /// # Errors
    ///
    /// Returns an error if the log distance is out of range.
    pub const fn window_log_max(&mut self, log_distance: Option<NonZeroU8>) -> Result<(), Error> {
        use crate::stream;
        stream::set_window_log_max(&mut self.window_log_max, log_distance)
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// `true` requires the frame's magic header; `false` expects a magicless
    /// frame (magic-bearing input is rejected). By default, (neither set) both
    /// are accepted.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) {
        self.magicbytes = Some(include_magicbytes);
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
    pub const fn finish_frame(&mut self) -> Result<(), Error> {
        if !self.state.decoded {
            // No frame has been started yet (no reads have happened): nothing
            // to consume, matching the reference's no-op case.
            return Ok(());
        }
        if !self.state.frame_complete {
            return Err(Error::InvalidState);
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
        if !self.state.decoded {
            let mut input = Vec::new();
            self.reader.read_to_end(&mut input)?;
            let workspace = &mut self.workspace;
            let output = &mut self.output;
            let result = decompress_all_with_dict_into_workspace(
                DecoderPipeline {
                    data: &input,
                    single_frame: self.single_frame,
                    dict: self.dictionary.as_ref(),
                    max_window_size: window_log_max_bytes(self.window_log_max),
                    magicbytes: self.magicbytes,
                    max_block_size: self.max_block_size,
                    cancel: NeverCancelled,
                },
                workspace,
                output,
            );
            if let Err(e) = result {
                self.output.clear();
                return Err(io::Error::from(e));
            }
            self.state.decoded = true;
            self.pos = 0;
        }
        let out = &self.output;
        if self.pos >= out.len() {
            self.state.frame_complete = true;
            return Ok(0);
        }
        let n = buf.len().min(out.len() - self.pos);
        buf[..n].copy_from_slice(&out[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos >= out.len() {
            self.state.frame_complete = true;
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

/// Shared constructor state for `Encoder`: all fields that do not require
/// runtime allocation, with the given `reader`, `level` and `dictionary`.
fn encoder_base<R: BufRead>(
    reader: R,
    level: i32,
    dictionary: Option<DictState<'_>>,
) -> Encoder<'_, R> {
    Encoder {
        reader,
        level,
        dictionary,
        toggles: FrameToggles::default(),
        window_log: None,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        hash_log: None,
        chain_log: None,
        search_log: None,
        min_match: None,
        target_length: None,
        ldm_hash_log: None,
        ldm_bucket_size_log: None,
        ldm_min_match: None,
        ldm_hash_rate_log: None,
        job_size: None,
        overlap_log: None,
        stable_in_buffer: false,
        stable_out_buffer: false,
        src_size_hint: 0,
        max_block_size: 0,
        pledged_src_size: None,
        workspace: CompressWorkspace::new(),
        blocks: Vec::new(),
        pending: Vec::new(),
        pending_offset: 0,
        encoded: false,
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
    toggles: FrameToggles,
    window_log: Option<NonZeroU8>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<NonZeroU32>,
    strategy: Option<crate::parameters::Strategy>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<crate::compress::params::MinMatch>,
    target_length: Option<u32>,
    ldm_hash_log: Option<NonZeroU8>,
    ldm_bucket_size_log: Option<NonZeroU8>,
    ldm_min_match: Option<u32>,
    ldm_hash_rate_log: Option<NonZeroU8>,
    job_size: Option<usize>,
    overlap_log: Option<i32>,
    stable_in_buffer: bool,
    stable_out_buffer: bool,
    src_size_hint: u32,
    max_block_size: u32,

    pledged_src_size: Option<u64>,
    workspace: CompressWorkspace,
    blocks: Vec<u8>,
    pending: Vec<u8>,
    pending_offset: usize,
    encoded: bool,
}

impl<R: Read> Encoder<'static, BufReader<R>> {
    /// Creates a new encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is invalid or the dictionary cannot be loaded.
    pub fn new(reader: R, level: i32) -> Result<Self, Error> {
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
    pub fn with_buffer(reader: R, level: i32) -> Result<Self, Error> {
        Self::with_dictionary(reader, level, &[])
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is invalid or the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, level: i32, dictionary: &[u8]) -> Result<Self, Error> {
        validate_level(level)?;
        let _ = validate(dictionary)?;
        Ok(encoder_base(
            reader,
            level,
            if dictionary.is_empty() {
                None
            } else {
                Some(DictState::Raw(Cow::Owned(dictionary.to_owned())))
            },
        ))
    }
}

impl<'a, R: BufRead> FrameSettingsSource<'a> for Encoder<'a, R> {
    fn toggles(&self) -> FrameToggles {
        let Self { toggles, .. } = *self;
        toggles
    }
    fn pledged(&self) -> Option<u64> {
        let Self {
            pledged_src_size, ..
        } = *self;
        pledged_src_size
    }
    fn dictionary(&self) -> Option<DictState<'a>> {
        let Self { dictionary, .. } = self;
        dictionary.clone()
    }
    fn enable_ldm(&self) -> Option<bool> {
        let Self { enable_ldm, .. } = *self;
        enable_ldm
    }
    fn target_cblock_size(&self) -> Option<NonZeroU32> {
        let Self {
            target_cblock_size, ..
        } = *self;
        target_cblock_size
    }
    fn strategy(&self) -> Option<crate::parameters::Strategy> {
        let Self { strategy, .. } = *self;
        strategy
    }
    fn overrides(&self) -> crate::compress::params::ParamOverrides {
        let Self {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            ..
        } = *self;
        crate::compress::params::ParamOverrides {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
        }
    }
    fn max_block_size(&self) -> u32 {
        let Self { max_block_size, .. } = *self;
        max_block_size
    }
}

impl<R: BufRead> EncoderParamsView for Encoder<'_, R> {
    fn params_view(&mut self) -> crate::stream::EncoderParams<'_> {
        let Self {
            level,
            toggles,
            window_log,
            enable_ldm,
            target_cblock_size,
            strategy,
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            job_size,
            overlap_log,
            stable_in_buffer,
            stable_out_buffer,
            src_size_hint,
            max_block_size,
            ..
        } = self;
        crate::stream::EncoderParams {
            level,
            toggles,
            window_log,
            enable_ldm,
            target_cblock_size,
            strategy,
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            job_size,
            overlap_log,
            stable_in_buffer,
            stable_out_buffer,
            src_size_hint,
            max_block_size,
        }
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
    ) -> Result<Self, Error>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        Ok(encoder_base(
            reader,
            dictionary.level(),
            Some(DictState::Prepared(dictionary)),
        ))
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

    /// Sets the expected size of the input.
    ///
    /// The pledged size is validated at flush/finish time: an input whose
    /// length differs from the pledged size errors.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) {
        self.pledged_src_size = size;
    }

    /// Controls whether zstd should include a content checksum at the end of each frame.
    pub const fn include_checksum(&mut self, include_checksum: bool) {
        self.toggles.checksum = include_checksum;
    }

    /// Enables or disables storing of the dict id.
    pub const fn include_dictid(&mut self, include_dictid: bool) {
        self.toggles.include_dictid = include_dictid;
    }

    /// Enables or disables storing of the contentsize.
    pub const fn include_contentsize(&mut self, include_contentsize: bool) {
        self.toggles.include_contentsize = include_contentsize;
    }

    /// Enables or disables long-distance matching.
    ///
    /// This overrides the internal default heuristic (which enables LDM for
    /// BtOpt-and-stronger strategies with window log >= 27).
    pub const fn long_distance_matching(&mut self, long_distance_matching: bool) {
        self.enable_ldm = Some(long_distance_matching);
    }

    /// Sets the target size for compressed blocks.
    ///
    /// No value, or a value of zero, results in no constraint for the block sizes.
    pub const fn set_target_cblock_size(&mut self, target_size: Option<NonZeroU32>) {
        self.target_cblock_size = target_size;
    }

    /// Enables or disables the magic bytes at the beginning of each frame.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) {
        self.toggles.magicbytes = include_magicbytes;
    }

    /// Sets the maximum back-reference distance.
    ///
    /// The window size is capped at `1 << log_distance`; `0` selects the level's
    /// default.
    pub const fn window_log(&mut self, log_distance: Option<NonZeroU8>) {
        self.window_log = log_distance;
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
    pub fn flush(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        if !self.encoded {
            // Eager read-all: read the whole input and encode it once.
            let mut input = Vec::new();
            self.reader.read_to_end(&mut input)?;
            check_pledged_size(self.pledged_src_size, input.len())?;
            let settings = make_frame_settings(self.frame_settings_input(input.len()));
            let result = encode_frame_into_out(
                FrameCoreInput {
                    data: &input,
                    with_checksum: self.toggles.checksum,
                    level: self.level,
                    window_log: self.window_log,
                    settings: &settings,
                    dict_size: dict_content_size(&settings),
                    cancel: NeverCancelled,
                    sub_chunk_size: None,
                    job_last: true,
                    job_first: true,
                },
                &mut self.workspace,
                &mut self.blocks,
                &mut self.pending,
            );
            if let Err(e) = result {
                self.pending.clear();
                return Err(e);
            }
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
mod tests;
