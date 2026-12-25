//! Compress and decompress Zstd streams.

use core::num::NonZeroU8;
use core::num::NonZeroU32;

/// Mutable view over the parameter-bearing fields of a stream encoder.
/// Lets `apply_cparam` be shared between the read-side and write-side encoders.
pub(crate) struct EncoderParams<'a> {
    pub level: &'a mut i32,
    pub toggles: &'a mut crate::frame_toggles::FrameToggles,
    pub window_log: &'a mut Option<NonZeroU8>,
    pub enable_ldm: &'a mut Option<bool>,
    pub target_cblock_size: &'a mut Option<NonZeroU32>,
    pub strategy: &'a mut Option<crate::parameters::Strategy>,
}

pub(crate) fn apply_cparam(
    params: &mut EncoderParams<'_>,
    parameter: crate::parameters::CParameter,
) -> Result<(), crate::error::Error> {
    match parameter {
        crate::parameters::CParameter::CompressionLevel(level) => {
            crate::parameters::validate_level(level)?;
            *params.level = level;
        }
        crate::parameters::CParameter::WindowLog(log) => {
            if log > 31 {
                return Err(crate::error::Error::InvalidArgument("invalid window log"));
            }
            *params.window_log = if log == 0 {
                None
            } else {
                u8::try_from(log).ok().and_then(NonZeroU8::new)
            };
        }
        crate::parameters::CParameter::ChecksumFlag(enabled) => params.toggles.checksum = enabled,
        crate::parameters::CParameter::ContentSizeFlag(enabled) => {
            params.toggles.include_contentsize = enabled;
        }
        crate::parameters::CParameter::Format(format) => {
            params.toggles.magicbytes = matches!(format, crate::parameters::FrameFormat::One);
        }
        crate::parameters::CParameter::DictIdFlag(enabled) => {
            params.toggles.include_dictid = enabled;
        }
        crate::parameters::CParameter::EnableLongDistanceMatching(enabled) => {
            *params.enable_ldm = Some(enabled);
        }
        crate::parameters::CParameter::TargetCBlockSize(size) => {
            *params.target_cblock_size = NonZeroU32::new(size);
        }
        crate::parameters::CParameter::Strategy(strategy) => *params.strategy = Some(strategy),
        _ => {
            return Err(crate::error::Error::InvalidArgument(
                "parameter not implemented",
            ));
        }
    }
    Ok(())
}

/// Applies a compression parameter to the individual fields of a stream encoder.
///
/// Keeps the shared `EncoderParams` view construction in one place.
pub(crate) fn apply_cparam_to(
    level: &mut i32,
    toggles: &mut crate::frame_toggles::FrameToggles,
    window_log: &mut Option<NonZeroU8>,
    enable_ldm: &mut Option<bool>,
    target_cblock_size: &mut Option<NonZeroU32>,
    strategy: &mut Option<crate::parameters::Strategy>,
    parameter: crate::parameters::CParameter,
) -> Result<(), crate::error::Error> {
    apply_cparam(
        &mut EncoderParams {
            level,
            toggles,
            window_log,
            enable_ldm,
            target_cblock_size,
            strategy,
        },
        parameter,
    )
}

/// Applies a decompression parameter to the individual fields of a stream decoder.
///
/// Keeps the shared `DecoderParams` view construction in one place.
pub(crate) const fn apply_dparam_to(
    window_log_max: &mut Option<NonZeroU8>,
    magicbytes: &mut Option<bool>,
    parameter: crate::parameters::DParameter,
) -> Result<(), crate::error::Error> {
    apply_dparam(
        &mut DecoderParams {
            window_log_max,
            magicbytes,
        },
        parameter,
    )
}

/// Mutable view over the parameter-bearing fields of a stream decoder.
pub(crate) struct DecoderParams<'a> {
    pub window_log_max: &'a mut Option<NonZeroU8>,
    pub magicbytes: &'a mut Option<bool>,
}

pub(crate) const fn apply_dparam(
    params: &mut DecoderParams<'_>,
    parameter: crate::parameters::DParameter,
) -> Result<(), crate::error::Error> {
    match parameter {
        crate::parameters::DParameter::WindowLogMax(log) => {
            if log > 31 {
                return Err(crate::error::Error::InvalidArgument(
                    "invalid window log max",
                ));
            }
            *params.window_log_max = if log == 0 {
                None
            } else {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "log is validated <= 31; never truncates"
                )]
                {
                    NonZeroU8::new(log as u8)
                }
            };
        }
        crate::parameters::DParameter::Format(format) => {
            *params.magicbytes = Some(matches!(format, crate::parameters::FrameFormat::One));
        }
    }
    Ok(())
}

/// Borrow the dictionary for `make_frame_settings`: an owned `Raw` state is
/// re-borrowed as a shared slice so the temporary owning value is not moved.
pub(crate) fn logical_dictionary_state<'a>(
    state: &'a crate::dict::DictState<'a>,
) -> crate::dict::DictState<'a> {
    match state {
        crate::dict::DictState::Raw(std::borrow::Cow::Owned(b)) => {
            crate::dict::DictState::Raw(std::borrow::Cow::Borrowed(b))
        }
        crate::dict::DictState::Raw(std::borrow::Cow::Borrowed(b)) => {
            crate::dict::DictState::Raw(std::borrow::Cow::Borrowed(b))
        }
        crate::dict::DictState::Prepared(pp) => crate::dict::DictState::Prepared(pp),
        crate::dict::DictState::DecoderPrepared(pp) => crate::dict::DictState::DecoderPrepared(pp),
    }
}

/// Sets the maximum back-reference distance bound; rejects `log > 31`.
pub(crate) const fn set_window_log_max(
    slot: &mut Option<NonZeroU8>,
    log_distance: Option<NonZeroU8>,
) -> Result<(), crate::error::Error> {
    if let Some(log) = log_distance
        && log.get() > 31
    {
        return Err(crate::error::Error::InvalidArgument(
            "invalid window log max",
        ));
    }
    *slot = log_distance;
    Ok(())
}

pub(crate) const fn check_pledged_size(
    pledged: Option<u64>,
    len: usize,
) -> Result<(), crate::error::Error> {
    if let Some(pledged) = pledged
        && pledged != len as u64
    {
        return Err(crate::error::Error::InvalidArgument(
            "pledged size does not match actual input size",
        ));
    }
    Ok(())
}

pub(crate) const fn content_size_for(
    include_contentsize: bool,
    pledged: Option<u64>,
    len: usize,
) -> Option<u64> {
    if include_contentsize {
        match pledged {
            Some(p) => Some(p),
            None => Some(len as u64),
        }
    } else {
        None
    }
}

/// Shared frame-settings constructor: computes the content size from the
/// content-size toggle and delegates to [`frame_settings`].
pub(crate) const fn make_frame_settings(
    toggles: crate::frame_toggles::FrameToggles,
    pledged: Option<u64>,
    len: usize,
    dictionary: Option<crate::dict::DictState<'_>>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<NonZeroU32>,
    strategy: Option<crate::parameters::Strategy>,
) -> crate::compress::FrameSettings<'_> {
    frame_settings(
        toggles.magicbytes,
        content_size_for(toggles.include_contentsize, pledged, len),
        dictionary,
        toggles.include_dictid,
        enable_ldm,
        target_cblock_size,
        strategy,
    )
}

pub(crate) const fn frame_settings(
    magicbytes: bool,
    content_size: Option<u64>,
    dictionary: Option<crate::dict::DictState<'_>>,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<NonZeroU32>,
    strategy: Option<crate::parameters::Strategy>,
) -> crate::compress::FrameSettings<'_> {
    crate::compress::FrameSettings {
        block_size_max: crate::compress::DEFAULT_MAX_BLOCK_SIZE,
        magicbytes,
        content_size,
        dictionary,
        dict_id: None,
        include_dictid,
        enable_ldm,
        target_cblock_size,
        strategy,
    }
}

#[cfg(feature = "async")]
pub mod async_io;
pub mod read;
#[cfg(feature = "parallel")]
pub(crate) mod sync_parallel;
pub mod write;

pub mod functions;

pub use self::functions::{
    compress_file, compress_file_into, compress_sized, compress_sized_into, copy_decode,
    copy_encode, decode_all, decompressed_size, encode_all,
};
pub use self::read::Decoder;
pub use self::write::{AutoFinishEncoder, Encoder, FinishError};

#[cfg(any(feature = "parallel", feature = "async"))]
/// Everything needed to encode one chunk: frame toggles, pledged size,
/// strategy, LDM override, target block size, dictionary snapshot, checksum
/// and level/window-log, plus the chunk bytes.
#[derive(Clone, Copy)]
pub(crate) struct ChunkEncodeCtx<'a> {
    pub chunk: &'a [u8],
    pub toggles: crate::frame_toggles::FrameToggles,
    pub pledged: Option<u64>,
    pub strategy: Option<crate::parameters::Strategy>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub dictionary: Option<&'a (std::sync::Arc<[u8]>, Option<NonZeroU32>)>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
}

#[cfg(any(feature = "parallel", feature = "async"))]
/// Shared chunker job: builds the frame settings inside the job closure,
/// then encodes `chunk` into `out`. Used by both the sync parallel path and
/// the async parallel wrapper.
pub(crate) fn encode_chunk<C: crate::cancel::CancelCheck>(
    ctx: ChunkEncodeCtx<'_>,
    cancel: &C,
    workspace: &mut crate::workspace::CompressWorkspace,
    blocks: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<(), crate::error::Error> {
    let ChunkEncodeCtx {
        chunk,
        toggles,
        pledged,
        strategy,
        enable_ldm,
        target_cblock_size,
        dictionary,
        checksum,
        level,
        window_log,
    } = ctx;
    let chunk_len = chunk.len();
    let (dict_id, dictionary_state) = match dictionary {
        None => (None, None),
        Some((bytes, dict_id)) => (
            *dict_id,
            Some(crate::dict::DictState::Raw(std::borrow::Cow::Borrowed(
                bytes,
            ))),
        ),
    };
    let mut settings = make_frame_settings(
        toggles,
        pledged,
        chunk_len,
        dictionary_state,
        enable_ldm,
        target_cblock_size,
        strategy,
    );
    settings.dict_id = dict_id;
    crate::compress::encode_frame_into_out(
        crate::compress::FrameCoreInput {
            data: chunk,
            with_checksum: checksum,
            level,
            window_log,
            settings: &settings,
            dict_size: crate::compress::dict_content_size(&settings),
            cancel,
            sub_chunk_size: None,
            job_last: true,
            job_first: true,
        },
        workspace,
        blocks,
        out,
    )
}
#[cfg(feature = "parallel")]
/// Owned chunk context for the parallel dispatch path (chunk and dictionary
/// shared via `Arc`).
pub(crate) struct ChunkEncodeJobCtx {
    pub chunk: std::sync::Arc<[u8]>,
    pub toggles: crate::frame_toggles::FrameToggles,
    pub pledged: Option<u64>,
    pub strategy: Option<crate::parameters::Strategy>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub dictionary: Option<(std::sync::Arc<[u8]>, Option<NonZeroU32>)>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
    pub cancel: std::sync::Arc<crate::cancel::CancelFlag>,
}

#[cfg(feature = "parallel")]
/// Shared chunk-dispatch job: captures the owned chunk/dictionary/cancel and
/// runs `encode_chunk` on the claimed slot. Used by the sync parallel path
/// and the async parallel wrapper.
pub(crate) fn encode_chunk_job(
    ctx: ChunkEncodeJobCtx,
) -> impl FnOnce(
    &mut crate::workspace::CompressWorkspace,
    &mut Vec<u8>,
    &mut Vec<u8>,
) -> Result<(), crate::error::Error>
+ Send
+ Sync
+ 'static {
    let ChunkEncodeJobCtx {
        chunk,
        toggles,
        pledged,
        strategy,
        enable_ldm,
        target_cblock_size,
        dictionary,
        checksum,
        level,
        window_log,
        cancel,
    } = ctx;
    move |workspace, blocks, out| {
        encode_chunk(
            ChunkEncodeCtx {
                chunk: chunk.as_ref(),
                toggles,
                pledged,
                strategy,
                enable_ldm,
                target_cblock_size,
                dictionary: dictionary.as_ref(),
                checksum,
                level,
                window_log,
            },
            &cancel,
            workspace,
            blocks,
            out,
        )
    }
}

/// Shared writer loop: writes `frame[*offset..]` into `writer`, advancing the
/// offset; errors if `writer.write` returns zero bytes. Used by the sync
/// parallel path and the serial flush (paired with the write-offset guards).
pub(crate) fn write_frame<W: std::io::Write>(
    writer: &mut W,
    frame: &[u8],
    offset: &mut usize,
) -> std::io::Result<()> {
    while *offset < frame.len() {
        let n = writer.write(&frame[*offset..])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "writer returned zero bytes",
            ));
        }
        *offset += n;
    }
    Ok(())
}

macro_rules! encoder_set_parameter_method {
    () => {
        /// Sets the given zstd compression parameter.
        ///
        /// Applied parameters: `CompressionLevel`, `WindowLog`, `ChecksumFlag`,
        /// `ContentSizeFlag`, `Format` (magicbytes), `DictIdFlag`,
        /// `EnableLongDistanceMatching`, `TargetCBlockSize` and `Strategy`.
        /// Other variants return `InvalidArgument`.
        ///
        /// # Errors
        ///
        /// Returns an error if the parameter is out of range or not implemented.
        pub fn set_parameter(
            &mut self,
            parameter: crate::parameters::CParameter,
        ) -> Result<(), crate::error::Error> {
            crate::stream::apply_cparam_to(
                &mut self.level,
                &mut self.toggles,
                &mut self.window_log,
                &mut self.enable_ldm,
                &mut self.target_cblock_size,
                &mut self.strategy,
                parameter,
            )
        }
    };
}

pub(crate) use encoder_set_parameter_method;
macro_rules! encoder_toggle_methods {
    () => {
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
    };
}

pub(crate) use encoder_toggle_methods;
macro_rules! encoder_window_log_max_method {
    () => {
        /// Sets the maximum back-reference distance.
        ///
        /// Stored; enforcement happens at decompress time.
        ///
        /// # Errors
        ///
        /// Returns an error if the log distance is out of range.
        pub const fn window_log_max(
            &mut self,
            log_distance: Option<NonZeroU8>,
        ) -> std::result::Result<(), crate::error::Error> {
            crate::stream::set_window_log_max(&mut self.window_log_max, log_distance)
        }
    };
}

pub(crate) use encoder_window_log_max_method;

#[cfg(test)]
mod tests {
    // Compile-level wiring checks: the write-side Encoder must be reachable
    // via `stream::Encoder` (matching zstd-rs), and the read-side Encoder must
    // remain reachable via `stream::read::Encoder` (it is the Read-based
    // compressor, kept in the read side by design).

    fn write_encoder_type()
    -> std::marker::PhantomData<crate::stream::Encoder<'static, std::io::Cursor<Vec<u8>>>> {
        std::marker::PhantomData
    }

    fn read_encoder_type()
    -> std::marker::PhantomData<crate::stream::read::Encoder<'static, std::io::Cursor<Vec<u8>>>>
    {
        std::marker::PhantomData
    }

    #[test]
    fn write_encoder_is_reexported() {
        let _ = write_encoder_type();
    }

    #[test]
    fn read_encoder_stays_on_read_side() {
        let _ = read_encoder_type();
    }
}
