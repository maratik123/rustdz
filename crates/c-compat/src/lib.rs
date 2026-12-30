//! Thin C-API compatibility wrappers over the `rustdz` low-level core.
//!
//! No algorithm lives here: every operation delegates to
//! `IncrementalDecoder` / `IncrementalCompressor` / `BufferedDecompressor`
//! / external-sequence helpers / `finalize_dictionary`.
//!
//! Divergences from the C reference:
//!
//! * C error codes (`ZSTD_error_*`) become `Result<_, rustdz::Error>`;
//!   `set_parameter` / `get_parameter` return the stored value as `i32`
//!   instead of a C `size_t`.
//! * `sizeof_cctx` / `sizeof_dctx` use the Rust struct size plus the
//!   core workspace capacity, not C's dynamic consumption.
//! * `estimate_*` port the C formulas (using core `CParams`); C struct
//!   sizes that have no Rust analogue (`ZSTD_CCtx`, `ZSTD_DCtx`) are
//!   approximated by the corresponding Rust wrapper sizes, so values are
//!   advisory budgets, not byte-identical to C. `estimate_*_usingCParams`
//!   is not exposed separately: in C, `ZSTD_compressionParameters` has no
//!   `maxBlockSize` field (it lives in `ZSTD_CCtx_params` and is resolved
//!   to the default `BLOCKSIZE_MAX` by `ZSTD_makeCCtxParamsFromCParams`),
//!   so the `usingCParams` path always uses `resolve_max_block_size(0)`,
//!   exactly what `estimate_using_cparams_internal` hardcodes. The
//!   level-based `estimate_*` therefore already cover it.
//! * `CCtx` requires `C: CancelCheck + Clone` (the plan's bare
//!   `CancelCheck` bound cannot rebuild the inner compressor after a
//!   `reset_session_only` without a second cancel token) and leaks one
//!   `FrameSettings` per lazy rebuild via `Box::leak`, because
//!   `IncrementalCompressor` borrows settings for `'a` and a stored
//!   settings field cannot be borrowed by an inner stored in the same
//!   struct without `unsafe`.
//! * `RepStartType` is the underlying `[u32; 3]` array (core keeps the
//!   alias `pub(crate)`); the alias is defined here.
//! * Stable-output violations return `Error::InvalidArgument` (C
//!   `stabilityCondition_notRespected`), checked by the wrapper before
//!   delegating, so the core's `InvalidState` stable check is not
//!   surfaced for this case.
//! * `SeqStore` is re-exported as-is and its public shape is deferred.

#![deny(missing_docs)]

pub use rustdz::Error;
pub use rustdz::cancel::CancelCheck;
pub use rustdz::cancel::NeverCancelled;
pub use rustdz::compress::incremental::{EndDirective, IncrementalResult};
pub use rustdz::compress::sequences::external::{
    BlockSummary, ExternalCompressParams, ExternalSequence, SequenceFlags,
};
pub use rustdz::compress::sequences::seq_store::SeqStore;
pub use rustdz::decompress::buffered::BufferedFeed;
pub use rustdz::decompress::incremental::Stage;
pub use rustdz::dict::state::DictState;
pub use rustdz::parameters::{CParameter, DParameter};

use rustdz::compress::incremental::{IncrementalCompressor, IncrementalCompressorConfig};
use rustdz::compress::sequences::external;
use rustdz::decompress::buffered::BufferedDecompressor;
use rustdz::decompress::incremental::IncrementalDecoder;
use rustdz::dict::finalize::finalize_dictionary as core_finalize_dictionary;
use rustdz::dict::finalize::gen_random_dict as core_gen_random_dict;
use rustdz::frame_toggles::FrameToggles;
use rustdz::stream::{
    EncoderParams, FrameSettingsInput, apply_cparam, get_c_parameter, make_frame_settings,
    set_c_parameter_stored,
};
use std::num::{NonZeroU8, NonZeroU32};

/// Repcode history (`[1, 4, 8]` initially): the core `RepStartType` alias.
pub type RepStartType = [u32; 3];

fn check_stable_out(
    enabled: bool,
    expected_dst: &mut Option<(usize, usize)>,
    dst: &[u8],
) -> Result<(), Error> {
    if enabled {
        let key = (dst.as_ptr() as usize, dst.len());
        match expected_dst {
            None => *expected_dst = Some(key),
            Some(prev) if *prev != key => {
                return Err(Error::InvalidArgument("stable output buffer changed"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Inner decoder operations shared by `DCtx` and `DStream`.
pub trait StableOutInner<'a> {
    /// Reset the inner decoder.
    fn reset(&mut self);
    /// Reset only the inner session.
    fn reset_session_only(&mut self);
    /// Reset inner stored parameters.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    fn reset_parameters(&mut self) -> Result<(), Error>;
    /// Begin a frame on the inner decoder.
    ///
    /// # Errors
    ///
    /// Currently always succeeds.
    fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error>;
    /// Begin a frame using the registered dictionary.
    ///
    /// # Errors
    ///
    /// Currently always succeeds.
    fn begin_with_registration(&mut self) -> Result<(), Error>;
    /// Register a dictionary on the inner decoder.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error>;
    /// Register a dictionary prefix on the inner decoder.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error>;
    /// Set an inner decompression parameter.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame, and
    /// `Error::InvalidArgument` for unsupported or out-of-bounds parameters.
    fn set_d_parameter(&mut self, parameter: DParameter) -> Result<i32, Error>;
    /// Read a stored inner decompression parameter.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidArgument` for an unsupported parameter.
    fn get_d_parameter(&self, parameter: DParameter) -> Result<i32, Error>;
}

impl<'a, C: CancelCheck + Copy> StableOutInner<'a> for IncrementalDecoder<'a, C> {
    fn reset(&mut self) {
        IncrementalDecoder::reset(self);
    }
    fn reset_session_only(&mut self) {
        IncrementalDecoder::reset_session_only(self);
    }
    fn reset_parameters(&mut self) -> Result<(), Error> {
        IncrementalDecoder::reset_parameters(self)
    }
    fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        IncrementalDecoder::begin(self, dict)
    }
    fn begin_with_registration(&mut self) -> Result<(), Error> {
        IncrementalDecoder::begin_with_registration(self)
    }
    fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        IncrementalDecoder::ref_dict(self, dict)
    }
    fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error> {
        IncrementalDecoder::ref_prefix(self, dict)
    }
    fn set_d_parameter(&mut self, parameter: DParameter) -> Result<i32, Error> {
        IncrementalDecoder::set_d_parameter(self, parameter)
    }
    fn get_d_parameter(&self, parameter: DParameter) -> Result<i32, Error> {
        IncrementalDecoder::get_d_parameter(self, parameter)
    }
}

impl<'a, C: CancelCheck + Copy> StableOutInner<'a> for BufferedDecompressor<'a, C> {
    fn reset(&mut self) {
        BufferedDecompressor::reset(self);
    }
    fn reset_session_only(&mut self) {
        BufferedDecompressor::reset_session_only(self);
    }
    fn reset_parameters(&mut self) -> Result<(), Error> {
        BufferedDecompressor::reset_parameters(self)
    }
    fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        BufferedDecompressor::begin(self, dict)
    }
    fn begin_with_registration(&mut self) -> Result<(), Error> {
        BufferedDecompressor::begin_with_registration(self)
    }
    fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        BufferedDecompressor::ref_dict(self, dict)
    }
    fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error> {
        BufferedDecompressor::ref_prefix(self, dict)
    }
    fn set_d_parameter(&mut self, parameter: DParameter) -> Result<i32, Error> {
        BufferedDecompressor::set_d_parameter(self, parameter)
    }
    fn get_d_parameter(&self, parameter: DParameter) -> Result<i32, Error> {
        BufferedDecompressor::get_d_parameter(self, parameter)
    }
}

/// Decoder wrapper tracking stable-output buffer identity.
pub struct StableOutDecoder<I> {
    inner: I,
    stable_out_enabled: bool,
    expected_dst: Option<(usize, usize)>,
}

impl<'a, I: StableOutInner<'a>> StableOutDecoder<I> {
    /// Resets session, registration and stored parameters.
    pub fn reset(&mut self) {
        self.inner.reset();
        self.expected_dst = None;
    }

    /// Resets session state, preserving the registration.
    pub fn reset_session_only(&mut self) {
        self.inner.reset_session_only();
        self.expected_dst = None;
    }

    /// Resets session and stored parameters.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn reset_parameters(&mut self) -> Result<(), Error> {
        self.inner.reset_parameters()?;
        self.expected_dst = None;
        Ok(())
    }

    /// Begins a frame with an explicit dictionary.
    ///
    /// # Errors
    ///
    /// Currently always succeeds.
    pub fn decompress_begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        self.inner.begin(dict)?;
        self.expected_dst = None;
        Ok(())
    }

    /// Begins a frame using the registered dictionary.
    ///
    /// # Errors
    ///
    /// Currently always succeeds.
    pub fn decompress_begin_with_registration(&mut self) -> Result<(), Error> {
        self.inner.begin_with_registration()?;
        self.expected_dst = None;
        Ok(())
    }

    /// Registers a dictionary for the next frame.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        self.inner.ref_dict(dict)
    }

    /// Registers a dictionary prefix for the next frame.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error> {
        self.inner.ref_prefix(dict)
    }

    /// Registers several dictionaries, promoting the first registration to a set.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_multiple_dicts(&mut self, dicts: &[&'a DictState<'a>]) -> Result<(), Error> {
        for dict in dicts {
            self.inner.ref_dict(Some(*dict))?;
        }
        Ok(())
    }

    /// Sets a decompression parameter, returning the stored value.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame, and
    /// `Error::InvalidArgument` for unsupported or out-of-bounds parameters.
    pub fn set_parameter(&mut self, parameter: DParameter) -> Result<i32, Error> {
        let stored = self.inner.set_d_parameter(parameter)?;
        if let DParameter::StableOutBuffer(enabled) = parameter {
            self.stable_out_enabled = enabled;
        }
        Ok(stored)
    }

    /// Reads a stored decompression parameter.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidArgument` for an unsupported parameter.
    pub fn get_parameter(&self, parameter: DParameter) -> Result<i32, Error> {
        self.inner.get_d_parameter(parameter)
    }
}

/// Exact-feed decoder over `IncrementalDecoder` (`ZSTD_decompressContinue`).
pub type DCtx<'a, C> = StableOutDecoder<IncrementalDecoder<'a, C>>;

impl<C: CancelCheck + Copy> DCtx<'_, C> {
    /// Creates an uninitialized decoder.
    pub const fn new(magicless: bool, window_log_max: Option<NonZeroU8>, cancel: C) -> Self {
        let max_window_size = match window_log_max {
            Some(log) => Some(1u64 << log.get()),
            None => None,
        };
        Self {
            inner: IncrementalDecoder::new(magicless, max_window_size, cancel),
            stable_out_enabled: false,
            expected_dst: None,
        }
    }

    /// Number of bytes the next `decompress_continue` call expects.
    #[must_use]
    pub const fn next_src_size(&self) -> usize {
        self.inner.next_src_size()
    }

    /// Decodes exactly `next_src_size()` bytes of `src` into `dst`.
    ///
    /// # Errors
    ///
    /// Returns `Error` when the stable-output buffer changed, the input
    /// size is wrong, or decoding fails.
    pub fn decompress_continue(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        check_stable_out(self.stable_out_enabled, &mut self.expected_dst, dst)?;
        self.inner.decompress_continue(src, dst)
    }

    /// Current decode stage.
    #[must_use]
    pub const fn stage(&self) -> Stage {
        self.inner.stage()
    }

    /// Rust struct size plus the decoder workspace capacity.
    #[must_use]
    pub const fn sizeof_dctx(&self) -> usize {
        size_of::<Self>() + self.inner.workspace_capacity()
    }
}

/// Lazy-rebuild compressor over `IncrementalCompressor` (`ZSTD_compressStream2`).
pub struct CCtx<'a, C: CancelCheck + Clone> {
    level: i32,
    toggles: FrameToggles,
    window_log: Option<NonZeroU8>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<NonZeroU32>,
    strategy: Option<rustdz::parameters::Strategy>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<rustdz::compress::MinMatch>,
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
    dictionary: Option<&'a DictState<'a>>,
    pledged: Option<u64>,
    cancel: C,
    inner: Option<IncrementalCompressor<'a, C>>,
    dirty: bool,
}

/// Builder for [`CCtx`]; see [`CCtx::builder`].
pub struct CCtxBuilder<'a> {
    level: i32,
    window_log: Option<NonZeroU8>,
    dictionary: Option<&'a DictState<'a>>,
    pledged: Option<u64>,
    src_size_hint: u32,
    include_contentsize: bool,
    with_checksum: bool,
}

impl<'a> CCtxBuilder<'a> {
    /// Sets the compression level.
    #[must_use]
    pub const fn level(mut self, level: i32) -> Self {
        self.level = level;
        self
    }

    /// Sets the window log.
    #[must_use]
    pub const fn window_log(mut self, window_log: Option<NonZeroU8>) -> Self {
        self.window_log = window_log;
        self
    }

    /// Sets the dictionary.
    #[must_use]
    pub const fn dictionary(mut self, dictionary: Option<&'a DictState<'a>>) -> Self {
        self.dictionary = dictionary;
        self
    }

    /// Sets the pledged input size.
    #[must_use]
    pub const fn pledged(mut self, pledged: Option<u64>) -> Self {
        self.pledged = pledged;
        self
    }

    /// Sets the source size hint.
    #[must_use]
    pub const fn src_size_hint(mut self, src_size_hint: u32) -> Self {
        self.src_size_hint = src_size_hint;
        self
    }

    /// Sets whether frames include the content size.
    #[must_use]
    pub const fn include_contentsize(mut self, include_contentsize: bool) -> Self {
        self.include_contentsize = include_contentsize;
        self
    }

    /// Sets whether frames include a checksum.
    #[must_use]
    pub const fn with_checksum(mut self, with_checksum: bool) -> Self {
        self.with_checksum = with_checksum;
        self
    }

    /// Builds a compressor; parameters are applied lazily on the first call.
    #[must_use]
    pub const fn build<C: CancelCheck + Clone>(self, cancel: C) -> CCtx<'a, C> {
        CCtx {
            level: self.level,
            toggles: FrameToggles {
                checksum: self.with_checksum,
                magicbytes: true,
                include_contentsize: self.include_contentsize,
                include_dictid: true,
            },
            window_log: self.window_log,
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
            src_size_hint: self.src_size_hint,
            max_block_size: 0,
            dictionary: self.dictionary,
            pledged: self.pledged,
            cancel,
            inner: None,
            dirty: false,
        }
    }
}

impl<'a, C: CancelCheck + Clone> CCtx<'a, C> {
    /// Creates a builder for a compressor with default settings.
    #[must_use]
    pub const fn builder() -> CCtxBuilder<'a> {
        CCtxBuilder {
            level: rustdz::DEFAULT_COMPRESSION_LEVEL,
            window_log: None,
            dictionary: None,
            pledged: None,
            src_size_hint: 0,
            include_contentsize: true,
            with_checksum: false,
        }
    }

    const fn overrides(&self) -> rustdz::compress::ParamOverrides {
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
        rustdz::compress::ParamOverrides {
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

    const fn params_view(&mut self) -> EncoderParams<'_> {
        EncoderParams {
            level: &mut self.level,
            toggles: &mut self.toggles,
            window_log: &mut self.window_log,
            enable_ldm: &mut self.enable_ldm,
            target_cblock_size: &mut self.target_cblock_size,
            strategy: &mut self.strategy,
            hash_log: &mut self.hash_log,
            chain_log: &mut self.chain_log,
            search_log: &mut self.search_log,
            min_match: &mut self.min_match,
            target_length: &mut self.target_length,
            ldm_hash_log: &mut self.ldm_hash_log,
            ldm_bucket_size_log: &mut self.ldm_bucket_size_log,
            ldm_min_match: &mut self.ldm_min_match,
            ldm_hash_rate_log: &mut self.ldm_hash_rate_log,
            job_size: &mut self.job_size,
            overlap_log: &mut self.overlap_log,
            stable_in_buffer: &mut self.stable_in_buffer,
            stable_out_buffer: &mut self.stable_out_buffer,
            src_size_hint: &mut self.src_size_hint,
            max_block_size: &mut self.max_block_size,
        }
    }

    fn rebuild(&mut self, src_len: usize) {
        let settings = make_frame_settings(FrameSettingsInput {
            toggles: self.toggles,
            pledged: self.pledged,
            len: src_len,
            dictionary: self.dictionary.cloned(),
            enable_ldm: self.enable_ldm,
            target_cblock_size: self.target_cblock_size,
            strategy: self.strategy,
            overrides: self.overrides(),
            max_block_size: self.max_block_size,
        });
        let settings_ref: &'a rustdz::compress::FrameSettings<'a> = Box::leak(Box::new(settings));
        self.inner = Some(IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: self.level,
                window_log: self.window_log,
                settings: settings_ref,
                pledged: self.pledged,
                src_size_hint: self.src_size_hint,
                include_contentsize: self.toggles.include_contentsize,
                with_checksum: self.toggles.checksum,
                nb_workers: 0,
            },
            self.cancel.clone(),
        ));
        self.dirty = false;
    }

    /// Compresses `src` into `dst` under `directive`.
    ///
    /// # Errors
    ///
    /// Returns `Error` when cancelled, the pledged size mismatches the
    /// input, or encoding fails.
    pub fn compress_stream2(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
        directive: EndDirective,
    ) -> Result<IncrementalResult, Error> {
        if self.inner.is_none() || self.dirty {
            self.rebuild(src.len());
        }
        match &mut self.inner {
            Some(inner) => inner.compress(src, dst, directive),
            None => unreachable!("rebuild just created an inner compressor"),
        }
    }

    /// Sets a compression parameter, returning the stored value. The change
    /// takes effect on the next `compress_stream2` call.
    ///
    /// # Errors
    ///
    /// Returns `Error` when a parameter fails validation.
    pub fn set_parameter(&mut self, parameter: CParameter) -> Result<i32, Error> {
        let mut params = self.params_view();
        let result = match parameter {
            CParameter::StableInBuffer(_)
            | CParameter::StableOutBuffer(_)
            | CParameter::SrcSizeHint(_)
            | CParameter::MaxBlockSize(_) => set_c_parameter_stored(&mut params, parameter),
            _ => {
                apply_cparam(&mut params, parameter)?;
                Ok(stored_value(&params, parameter))
            }
        };
        if result.is_ok() {
            self.dirty = true;
        }
        result
    }

    /// Reads a stored compression parameter.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidArgument` for an unsupported parameter.
    pub fn get_parameter(&self, parameter: CParameter) -> Result<i32, Error> {
        let mut copied = CopiedParams::from(self);
        let params = copied.view();
        match parameter {
            CParameter::StableInBuffer(_)
            | CParameter::StableOutBuffer(_)
            | CParameter::SrcSizeHint(_)
            | CParameter::MaxBlockSize(_) => get_c_parameter(&params, parameter),
            _ => Ok(stored_value(&params, parameter)),
        }
    }

    /// Resets session state; the inner compressor is rebuilt on the next call.
    pub fn reset_session_only(&mut self) {
        self.inner = None;
        self.dirty = false;
    }

    /// Rust struct size plus the inner workspace capacity (0 when unbuilt).
    #[must_use]
    pub fn sizeof_cctx(&self) -> usize {
        size_of::<Self>()
            + self
                .inner
                .as_ref()
                .map_or(0, IncrementalCompressor::workspace_capacity)
    }

    /// Advisory input buffer size (`ZSTD_CStreamInSize`).
    #[must_use]
    pub const fn cstream_in_size() -> usize {
        cstream_in_size()
    }

    /// Advisory output buffer size (`ZSTD_CStreamOutSize`).
    #[must_use]
    pub const fn cstream_out_size() -> usize {
        cstream_out_size()
    }
}

struct CopiedParams {
    level: i32,
    toggles: FrameToggles,
    window_log: Option<NonZeroU8>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<NonZeroU32>,
    strategy: Option<rustdz::parameters::Strategy>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<rustdz::compress::MinMatch>,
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
}

impl CopiedParams {
    const fn from<C: CancelCheck + Clone>(ctx: &CCtx<'_, C>) -> Self {
        Self {
            level: ctx.level,
            toggles: ctx.toggles,
            window_log: ctx.window_log,
            enable_ldm: ctx.enable_ldm,
            target_cblock_size: ctx.target_cblock_size,
            strategy: ctx.strategy,
            hash_log: ctx.hash_log,
            chain_log: ctx.chain_log,
            search_log: ctx.search_log,
            min_match: ctx.min_match,
            target_length: ctx.target_length,
            ldm_hash_log: ctx.ldm_hash_log,
            ldm_bucket_size_log: ctx.ldm_bucket_size_log,
            ldm_min_match: ctx.ldm_min_match,
            ldm_hash_rate_log: ctx.ldm_hash_rate_log,
            job_size: ctx.job_size,
            overlap_log: ctx.overlap_log,
            stable_in_buffer: ctx.stable_in_buffer,
            stable_out_buffer: ctx.stable_out_buffer,
            src_size_hint: ctx.src_size_hint,
            max_block_size: ctx.max_block_size,
        }
    }

    const fn view(&mut self) -> EncoderParams<'_> {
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
        } = &mut *self;
        EncoderParams {
            level: &mut *level,
            toggles: &mut *toggles,
            window_log: &mut *window_log,
            enable_ldm: &mut *enable_ldm,
            target_cblock_size: &mut *target_cblock_size,
            strategy: &mut *strategy,
            hash_log: &mut *hash_log,
            chain_log: &mut *chain_log,
            search_log: &mut *search_log,
            min_match: &mut *min_match,
            target_length: &mut *target_length,
            ldm_hash_log: &mut *ldm_hash_log,
            ldm_bucket_size_log: &mut *ldm_bucket_size_log,
            ldm_min_match: &mut *ldm_min_match,
            ldm_hash_rate_log: &mut *ldm_hash_rate_log,
            job_size: &mut *job_size,
            overlap_log: &mut *overlap_log,
            stable_in_buffer: &mut *stable_in_buffer,
            stable_out_buffer: &mut *stable_out_buffer,
            src_size_hint: &mut *src_size_hint,
            max_block_size: &mut *max_block_size,
        }
    }
}

fn stored_value(params: &EncoderParams<'_>, parameter: CParameter) -> i32 {
    match parameter {
        CParameter::CompressionLevel(_) => *params.level,
        CParameter::WindowLog(_) => params.window_log.map_or(0, |v| i32::from(v.get())),
        CParameter::HashLog(_) => params.hash_log.map_or(0, |v| i32::from(v.get())),
        CParameter::ChainLog(_) => params.chain_log.map_or(0, |v| i32::from(v.get())),
        CParameter::SearchLog(_) => params.search_log.map_or(0, |v| i32::from(v.get())),
        CParameter::MinMatch(_) => params.min_match.map_or(0, |v| v as i32),
        CParameter::TargetLength(_) => params
            .target_length
            .map_or(0, |v| i32::try_from(v).unwrap_or(i32::MAX)),
        CParameter::Strategy(_) => params.strategy.map_or(0, |s| strategy_c(s).cast_signed()),
        CParameter::EnableLongDistanceMatching(_) => params.enable_ldm.map_or(0, i32::from),
        CParameter::TargetCBlockSize(_) => params
            .target_cblock_size
            .map_or(0, |v| i32::try_from(v.get()).unwrap_or(i32::MAX)),
        CParameter::LdmHashLog(_) => params.ldm_hash_log.map_or(0, |v| i32::from(v.get())),
        CParameter::LdmMinMatch(_) => params
            .ldm_min_match
            .map_or(0, |v| i32::try_from(v).unwrap_or(i32::MAX)),
        CParameter::LdmBucketSizeLog(_) => {
            params.ldm_bucket_size_log.map_or(0, |v| i32::from(v.get()))
        }
        CParameter::LdmHashRateLog(_) => params.ldm_hash_rate_log.map_or(0, |v| i32::from(v.get())),
        CParameter::ChecksumFlag(_) => i32::from(params.toggles.checksum),
        CParameter::ContentSizeFlag(_) => i32::from(params.toggles.include_contentsize),
        CParameter::DictIdFlag(_) => i32::from(params.toggles.include_dictid),
        CParameter::Format(format) => match format {
            rustdz::parameters::FrameFormat::One => 1,
            rustdz::parameters::FrameFormat::Magicless => 0,
        },
        CParameter::JobSize(_) => params
            .job_size
            .map_or(0, |v| i32::try_from(v).unwrap_or(i32::MAX)),
        CParameter::OverlapSizeLog(_) => params.overlap_log.unwrap_or(0),
        CParameter::StableInBuffer(_) => i32::from(*params.stable_in_buffer),
        CParameter::StableOutBuffer(_) => i32::from(*params.stable_out_buffer),
        CParameter::SrcSizeHint(_) => i32::try_from(*params.src_size_hint).unwrap_or(i32::MAX),
        CParameter::MaxBlockSize(_) => i32::try_from(*params.max_block_size).unwrap_or(i32::MAX),
        _ => 0,
    }
}

/// Buffered decompressor over `BufferedDecompressor` (`ZSTD_decompressStream`).
pub type DStream<'a, C> = StableOutDecoder<BufferedDecompressor<'a, C>>;

impl<C: CancelCheck + Copy> DStream<'_, C> {
    /// Creates a buffered decompressor.
    pub fn new(
        magicless: bool,
        window_log_max: Option<NonZeroU8>,
        stable_out: bool,
        cancel: C,
    ) -> Self {
        Self {
            inner: BufferedDecompressor::new(
                magicless,
                window_log_max.map(|log| 1u64 << log.get()),
                stable_out,
                cancel,
            ),
            stable_out_enabled: stable_out,
            expected_dst: None,
        }
    }

    /// Feeds `src` and writes decoded bytes into `dst`.
    ///
    /// # Errors
    ///
    /// Returns `Error` when the stable-output buffer changed or decoding fails.
    pub fn decompress_stream(&mut self, src: &[u8], dst: &mut [u8]) -> Result<BufferedFeed, Error> {
        check_stable_out(self.stable_out_enabled, &mut self.expected_dst, dst)?;
        self.inner.feed(src, dst)
    }

    /// Advisory input buffer size (`ZSTD_DStreamInSize`).
    #[must_use]
    pub const fn dstream_in_size() -> usize {
        dstream_in_size()
    }

    /// Advisory output buffer size (`ZSTD_DStreamOutSize`).
    #[must_use]
    pub const fn dstream_out_size() -> usize {
        dstream_out_size()
    }
}
/// Advisory input buffer size (`ZSTD_DStreamInSize`): `BLOCKSIZE_MAX + blockHeaderSize`.
#[must_use]
pub const fn dstream_in_size() -> usize {
    131_072 + 3
}

/// Advisory output buffer size (`ZSTD_DStreamOutSize`): `BLOCKSIZE_MAX`.
#[must_use]
pub const fn dstream_out_size() -> usize {
    131_072
}

/// Advisory input buffer size (`ZSTD_CStreamInSize`): `BLOCKSIZE_MAX`.
#[must_use]
pub const fn cstream_in_size() -> usize {
    131_072
}

/// Advisory output buffer size (`ZSTD_CStreamOutSize`):
/// `compressBound(BLOCKSIZE_MAX) + blockHeaderSize + 4`.
#[must_use]
pub const fn cstream_out_size() -> usize {
    131_072 + (131_072 >> 8) + 3 + 4
}

/// Mirrors C `ZSTD_compressBound()`.
///
/// # Errors
///
/// Returns `Error::InvalidArgument` when `size >= ZSTD_MAX_INPUT_SIZE`.
pub const fn compress_bound(size: usize) -> Result<usize, Error> {
    rustdz::compress_bound(size)
}

/// Estimate for a one-shot context (`ZSTD_estimateCCtxSize`).
#[must_use]
pub fn estimate_cctx_size(max_level: i32) -> usize {
    if !rustdz::compression_level_range().contains(&max_level) {
        return 0;
    }
    let mut mem_budget = 0usize;
    for level in max_level.min(1)..=max_level {
        mem_budget = mem_budget.max(estimate_cctx_size_internal(level));
    }
    mem_budget
}

/// Estimate for a streaming context (`ZSTD_estimateCStreamSize`).
#[must_use]
pub fn estimate_cstream_size(max_level: i32) -> usize {
    if !rustdz::compression_level_range().contains(&max_level) {
        return 0;
    }
    let mut mem_budget = 0usize;
    for level in max_level.min(1)..=max_level {
        mem_budget = mem_budget.max(estimate_cstream_size_internal(level));
    }
    mem_budget
}

/// Estimate for a decompression context (`ZSTD_estimateDCtxSize`): the Rust `DCtx` size.
#[must_use]
pub const fn estimate_dctx_size() -> usize {
    size_of::<DCtx<'static, NeverCancelled>>()
}

/// Estimate for a streaming decompression context (`ZSTD_estimateDStreamSize`).
#[must_use]
pub fn estimate_dstream_size(max_window_size: usize) -> usize {
    let block_size = max_window_size.min(131_072);
    let in_buff_size = block_size;
    let out_buff_size = max_window_size
        .saturating_add(block_size.saturating_mul(2))
        .saturating_add(64);
    estimate_dctx_size()
        .saturating_add(in_buff_size)
        .saturating_add(out_buff_size)
}

/// Estimate for a streaming decompression context from a frame header
/// (`ZSTD_estimateDStreamSize_fromFrame`).
///
/// # Errors
///
/// Returns `Error::InvalidHeader` when the header is short, malformed,
/// or requires a window above the platform maximum.
pub fn estimate_dstream_size_from_frame(src: &[u8]) -> Result<usize, Error> {
    const WINDOWLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
        31
    } else {
        30
    };
    let header_input = if src.starts_with(&rustdz::format::magic::MAGIC) {
        src.get(4..).ok_or(Error::InvalidHeader)?
    } else {
        src
    };
    let (header, _) = rustdz::format::header::parse::parse_header(header_input)?;
    if header.window_size > (1u64 << WINDOWLOG_MAX) {
        return Err(Error::InvalidHeader);
    }
    let window_size = usize::try_from(header.window_size).map_err(|_| Error::InvalidHeader)?;
    Ok(estimate_dstream_size(window_size))
}

/// Compresses external sequences (`ZSTD_compressSequences`).
///
/// The Vec shape is kept here: a `compress_bound`-sized destination is
/// allocated and the core dst-capacity API is called with that capacity.
/// # Errors
///
/// Returns `Error` when sequences are invalid or encoding fails.
pub fn compress_sequences(
    seqs: &[ExternalSequence],
    src: &[u8],
    options: ExternalCompressParams,
) -> Result<Vec<u8>, Error> {
    let cap = rustdz::compress_bound(src.len())?;
    let mut dst = vec![0u8; cap];
    let written = external::compress_sequences(&mut dst, cap, seqs, src, options)?;
    dst.truncate(written);
    Ok(dst)
}

/// Compresses external sequences with literals (`ZSTD_compressSequencesAndLiterals`).
///
/// The Vec shape is kept here: a `compress_bound`-sized destination is
/// allocated and the core dst-capacity API is called with that capacity.
/// # Errors
///
/// Returns `Error` when sequences are invalid or encoding fails.
pub fn compress_sequences_and_literals(
    seqs: &[ExternalSequence],
    literals: &[u8],
    decompressed_size: usize,
    options: ExternalCompressParams,
) -> Result<Vec<u8>, Error> {
    let cap = rustdz::compress_bound(decompressed_size)?;
    let mut dst = vec![0u8; cap];
    let written = external::compress_sequences_and_literals(
        &mut dst,
        cap,
        seqs,
        literals,
        decompressed_size,
        options,
    )?;
    dst.truncate(written);
    Ok(dst)
}

/// Summarizes the first block (`ZSTD_get1BlockSummary`).
///
/// # Errors
///
/// Returns `Error::InvalidArgument` when the block has no delimiter.
pub fn get1_block_summary(seqs: &[ExternalSequence]) -> Result<BlockSummary, Error> {
    external::get1_block_summary(seqs)
}

/// Converts a block of external sequences (`ZSTD_convertBlockSequences`).
///
/// # Errors
///
/// Returns `Error::InvalidArgument` when the block is empty, too large,
/// or does not end with a delimiter.
pub fn convert_block_sequences(
    store: &mut SeqStore,
    in_seqs: &[ExternalSequence],
    prev_rep: RepStartType,
    repcode_resolution: bool,
    max_nb_seq: usize,
) -> Result<RepStartType, Error> {
    external::convert_block_sequences(store, in_seqs, prev_rep, repcode_resolution, max_nb_seq)
}

/// Finalizes a dictionary (`ZDICT_finalizeDictionary`).
///
/// # Errors
///
/// Returns `Error` when `max_size` is too small, `compression_level` is
/// out of range, or the header does not validate.
pub fn finalize_dictionary(
    content: &[u8],
    samples: &[&[u8]],
    max_size: usize,
    dict_id: u32,
    compression_level: i32,
) -> Result<Vec<u8>, Error> {
    core_finalize_dictionary(content, samples, max_size, dict_id, compression_level)
}

/// Generates a deterministic random dictionary (`genRandomDict`).
///
/// # Errors
///
/// Returns `Error` when `dict_size` is too small or the header does not
/// validate.
pub fn gen_random_dict(dict_id: u32, seed: u32, dict_size: usize) -> Result<Vec<u8>, Error> {
    core_gen_random_dict(dict_id, seed, dict_size)
}

// --- Estimate helpers (C zstd_compress.c:1744 / 1832 / 1898) ---

const fn aligned64(size: usize) -> usize {
    (size + 63) & !63
}

const fn resolve_max_block_size(max_block_size: usize) -> usize {
    if max_block_size == 0 {
        131_072
    } else {
        max_block_size
    }
}

const fn strategy_c(strategy: rustdz::parameters::Strategy) -> u32 {
    match strategy {
        rustdz::parameters::Strategy::Fast => 1,
        rustdz::parameters::Strategy::DFast => 2,
        rustdz::parameters::Strategy::Greedy => 3,
        rustdz::parameters::Strategy::Lazy => 4,
        rustdz::parameters::Strategy::Lazy2 => 5,
        rustdz::parameters::Strategy::BtLazy2 => 6,
        rustdz::parameters::Strategy::BtOpt => 7,
        rustdz::parameters::Strategy::BtUltra => 8,
        rustdz::parameters::Strategy::BtUltra2 => 9,
    }
}

const fn row_supported(strategy: rustdz::parameters::Strategy) -> bool {
    matches!(
        strategy,
        rustdz::parameters::Strategy::Greedy
            | rustdz::parameters::Strategy::Lazy
            | rustdz::parameters::Strategy::Lazy2
    )
}

const fn row_used(strategy: rustdz::parameters::Strategy, use_row: bool) -> bool {
    row_supported(strategy) && use_row
}

#[cfg(target_pointer_width = "64")]
const fn compressed_block_state_size() -> usize {
    5624
}
#[cfg(target_pointer_width = "32")]
const fn compressed_block_state_size() -> usize {
    4596
}

fn sizeof_match_state(params: &rustdz::compress::CParams, use_row: bool) -> usize {
    let chain_size = if params.strategy != rustdz::parameters::Strategy::Fast
        && !row_used(params.strategy, use_row)
    {
        1usize << params.chain_log.get()
    } else {
        0
    };
    let h_size = 1usize << params.hash_log.get();
    let hash_log3 = if params.min_match as u32 == 3 {
        params.window_log.get().min(17)
    } else {
        0
    };
    let h3_table_size = if hash_log3 != 0 {
        1usize << hash_log3
    } else {
        0
    };
    let table_space = chain_size * 4 + h_size * 4 + h3_table_size * 4;
    let opt_potential = aligned64((52 + 1) * 4)
        + aligned64((35 + 1) * 4)
        + aligned64((31 + 1) * 4)
        + aligned64((1 << 8) * 4)
        + aligned64(((1 << 12) + 3) * 8)
        + aligned64(((1 << 12) + 3) * 28);
    let lazy_additional = if row_used(params.strategy, use_row) {
        aligned64(h_size)
    } else {
        0
    };
    let opt_space = if strategy_c(params.strategy) >= 7 {
        opt_potential
    } else {
        0
    };
    table_space + opt_space + 128 + lazy_additional
}

struct LdmEstimate {
    enabled: bool,
    hash_log: u32,
    bucket_size_log: u32,
    min_match_length: u32,
}

fn resolve_ldm(params: &rustdz::compress::CParams) -> LdmEstimate {
    let enabled = strategy_c(params.strategy) >= 7 && params.window_log.get() >= 27;
    if !enabled {
        return LdmEstimate {
            enabled: false,
            hash_log: 0,
            bucket_size_log: 0,
            min_match_length: 0,
        };
    }
    let strategy = strategy_c(params.strategy);
    let hash_rate_log = 7 - strategy / 3;
    let hash_log = u32::from(params.window_log.get())
        .saturating_sub(hash_rate_log)
        .clamp(6, 30);
    let mut min_match_length = 64u32;
    if strategy >= 8 {
        min_match_length /= 2;
    }
    let bucket_size_log = strategy.clamp(4, 8).min(hash_log);
    LdmEstimate {
        enabled: true,
        hash_log,
        bucket_size_log,
        min_match_length,
    }
}

fn ldm_table_size(ldm: &LdmEstimate) -> usize {
    if !ldm.enabled {
        return 0;
    }
    let bucket_size = 1usize << (ldm.hash_log - ldm.bucket_size_log.min(ldm.hash_log));
    bucket_size + (1usize << ldm.hash_log) * 8
}

fn estimate_using_cparams_internal(
    params: &rustdz::compress::CParams,
    use_row: bool,
    buff_in: usize,
    buff_out: usize,
) -> usize {
    let window_size = 1usize << params.window_log.get();
    let block_size = resolve_max_block_size(0).min(window_size);
    let divider = if params.min_match as u32 == 3 { 3 } else { 4 };
    let max_nb_seq = block_size / divider;
    let token_space = 32 + block_size + aligned64(max_nb_seq * 8) + 3 * max_nb_seq;
    let tmp_workspace = 8920;
    let block_state_space = 2 * compressed_block_state_size();
    let match_state_size = sizeof_match_state(params, use_row);
    let ldm = resolve_ldm(params);
    let ldm_space = ldm_table_size(&ldm);
    let ldm_seq_space = if ldm.enabled {
        aligned64((block_size / usize::try_from(ldm.min_match_length).unwrap_or(1)) * 12)
    } else {
        0
    };
    let buffer_space = buff_in + buff_out;
    let cctx_space = size_of::<CCtx<'static, NeverCancelled>>();
    cctx_space
        + tmp_workspace
        + block_state_space
        + ldm_space
        + ldm_seq_space
        + match_state_size
        + token_space
        + buffer_space
}

fn estimate_using_cparams(
    params: &rustdz::compress::CParams,
    buff_in: usize,
    buff_out: usize,
) -> usize {
    if row_supported(params.strategy) {
        estimate_using_cparams_internal(params, false, buff_in, buff_out).max(
            estimate_using_cparams_internal(params, true, buff_in, buff_out),
        )
    } else {
        estimate_using_cparams_internal(params, false, buff_in, buff_out)
    }
}

fn estimate_cctx_size_internal(level: i32) -> usize {
    let mut largest = 0usize;
    for src_size in [16_384u64, 128 * 1024, 256 * 1024, 0] {
        if let Ok(params) = rustdz::compress::params_for_level_and_size(
            level,
            src_size,
            None,
            None,
            0,
            rustdz::compress::ParamOverrides::default(),
        ) {
            largest = largest.max(estimate_using_cparams(&params, 0, 0));
        }
    }
    largest
}

fn estimate_cstream_size_internal(level: i32) -> usize {
    let Ok(params) = rustdz::compress::params_for_level_and_size(
        level,
        0,
        None,
        None,
        0,
        rustdz::compress::ParamOverrides::default(),
    ) else {
        return 0;
    };
    let block_size = resolve_max_block_size(0).min(1usize << params.window_log.get());
    let in_buff_size = (1usize << params.window_log.get()) + block_size;
    let out_buff_size = match rustdz::compress_bound(block_size) {
        Ok(v) => v + 1,
        Err(_) => block_size + 1,
    };
    estimate_using_cparams(&params, in_buff_size, out_buff_size)
}
