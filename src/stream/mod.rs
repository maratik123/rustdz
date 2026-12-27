//! Compress and decompress Zstd streams.

pub use self::functions::{
    compress_file, compress_file_into, compress_sized, compress_sized_into, copy_decode,
    copy_encode, decode_all, decompressed_size, encode_all,
};
pub use self::read::Decoder;
pub use self::write::{AutoFinishEncoder, Encoder, FinishError};
#[cfg(any(feature = "parallel", feature = "async"))]
use crate::cancel::CancelCheck;
#[cfg(feature = "parallel")]
use crate::cancel::CancelFlag;
#[cfg(any(feature = "parallel", feature = "async"))]
use crate::compress;
use crate::compress::params::{MinMatch, ParamOverrides};
use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings};
#[cfg(any(feature = "parallel", feature = "async"))]
use crate::compress::{FrameCoreInput, encode_frame_into_out};
use crate::dict::DictState;
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters;
use crate::parameters::{CParameter, DParameter, FrameFormat, Strategy};
#[cfg(any(feature = "parallel", feature = "async"))]
use crate::workspace::CompressWorkspace;
use std::borrow::Cow;
use std::num::NonZeroU8;
use std::num::NonZeroU32;
#[cfg(any(feature = "parallel", feature = "async"))]
use std::sync::Arc;
#[cfg(feature = "async")]
pub mod async_io;
pub mod functions;
pub mod read;
#[cfg(feature = "parallel")]
pub(crate) mod sync_parallel;
pub mod write;

/// Mutable view over the parameter-bearing fields of a stream encoder.
/// Lets `apply_cparam` be shared between the read-side and write-side encoders.
pub(crate) struct EncoderParams<'a> {
    pub level: &'a mut i32,
    pub toggles: &'a mut FrameToggles,
    pub window_log: &'a mut Option<NonZeroU8>,
    pub enable_ldm: &'a mut Option<bool>,
    pub target_cblock_size: &'a mut Option<NonZeroU32>,
    pub strategy: &'a mut Option<Strategy>,
    pub hash_log: &'a mut Option<NonZeroU8>,
    pub chain_log: &'a mut Option<NonZeroU8>,
    pub search_log: &'a mut Option<NonZeroU8>,
    pub min_match: &'a mut Option<MinMatch>,
    pub target_length: &'a mut Option<u32>,
    pub ldm_hash_log: &'a mut Option<NonZeroU8>,
    pub ldm_bucket_size_log: &'a mut Option<NonZeroU8>,
    pub ldm_min_match: &'a mut Option<u32>,
    pub ldm_hash_rate_log: &'a mut Option<NonZeroU8>,
    pub job_size: &'a mut Option<usize>,
    pub overlap_log: &'a mut Option<i32>,
}

pub(crate) fn apply_cparam(
    params: &mut EncoderParams<'_>,
    parameter: CParameter,
) -> Result<(), Error> {
    match parameter {
        CParameter::CompressionLevel(level) => {
            parameters::validate_level(level)?;
            *params.level = level;
        }
        CParameter::WindowLog(log) => {
            if log > parameters::WINDOWLOG_MAX {
                return Err(Error::InvalidArgument("invalid window log"));
            }
            *params.window_log = if log == 0 {
                None
            } else {
                u8::try_from(log).ok().and_then(NonZeroU8::new)
            };
        }
        CParameter::ChecksumFlag(enabled) => params.toggles.checksum = enabled,
        CParameter::ContentSizeFlag(enabled) => {
            params.toggles.include_contentsize = enabled;
        }
        CParameter::Format(format) => {
            params.toggles.magicbytes = matches!(format, FrameFormat::One);
        }
        CParameter::DictIdFlag(enabled) => {
            params.toggles.include_dictid = enabled;
        }
        CParameter::EnableLongDistanceMatching(enabled) => {
            *params.enable_ldm = Some(enabled);
        }
        CParameter::TargetCBlockSize(size) => {
            *params.target_cblock_size = NonZeroU32::new(size);
        }
        CParameter::Strategy(strategy) => *params.strategy = Some(strategy),
        CParameter::HashLog(log) => {
            parameters::validate_cparam_bounds(CParameter::HashLog(log), log)?;
            *params.hash_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::ChainLog(log) => {
            parameters::validate_cparam_bounds(CParameter::ChainLog(log), log)?;
            *params.chain_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::SearchLog(log) => {
            parameters::validate_cparam_bounds(CParameter::SearchLog(log), log)?;
            *params.search_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::MinMatch(mm) => {
            parameters::validate_cparam_bounds(CParameter::MinMatch(mm), mm)?;
            *params.min_match = match u8::try_from(mm) {
                Ok(v) => MinMatch::from_u8(v),
                Err(_) => None,
            };
        }
        CParameter::TargetLength(tl) => {
            parameters::validate_cparam_bounds(CParameter::TargetLength(tl), tl)?;
            *params.target_length = if tl == 0 { None } else { Some(tl) };
        }
        CParameter::LdmHashLog(log) => {
            parameters::validate_cparam_bounds(CParameter::LdmHashLog(log), log)?;
            *params.ldm_hash_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::LdmMinMatch(mm) => {
            parameters::validate_cparam_bounds(CParameter::LdmMinMatch(mm), mm)?;
            *params.ldm_min_match = if mm == 0 { None } else { Some(mm) };
        }
        CParameter::LdmBucketSizeLog(log) => {
            parameters::validate_cparam_bounds(CParameter::LdmBucketSizeLog(log), log)?;
            *params.ldm_bucket_size_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::LdmHashRateLog(log) => {
            parameters::validate_cparam_bounds(CParameter::LdmHashRateLog(log), log)?;
            *params.ldm_hash_rate_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
        }
        CParameter::JobSize(size) => {
            *params.job_size = if size == 0 { None } else { Some(size as usize) };
        }
        CParameter::OverlapSizeLog(log) => {
            *params.overlap_log = if log == 0 {
                None
            } else {
                Some(i32::try_from(log).unwrap_or(i32::MAX))
            };
        }
    }
    Ok(())
}

/// C `ZSTD_WINDOWLOG_LIMIT_DEFAULT` (27): explicit `WindowLogMax(0)` and
/// the stream-decoder default bound.
pub(crate) const WINDOWLOG_LIMIT_DEFAULT: NonZeroU8 = NonZeroU8::new(27).unwrap();

/// Applies a decompression parameter to the individual fields of a stream decoder.
///
/// Keeps the shared `DecoderParams` view construction in one place.
pub(crate) const fn apply_dparam_to(
    window_log_max: &mut Option<NonZeroU8>,
    magicbytes: &mut Option<bool>,
    parameter: DParameter,
) -> Result<(), Error> {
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
    parameter: DParameter,
) -> Result<(), Error> {
    match parameter {
        DParameter::WindowLogMax(log) => {
            if log > parameters::WINDOWLOG_MAX {
                return Err(Error::InvalidArgument("invalid window log max"));
            }
            *params.window_log_max = if log == 0 {
                Some(WINDOWLOG_LIMIT_DEFAULT)
            } else {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "log is validated <= WINDOWLOG_MAX (<= 31); never truncates"
                )]
                {
                    NonZeroU8::new(log as u8)
                }
            };
        }
        DParameter::Format(format) => {
            *params.magicbytes = Some(matches!(format, FrameFormat::One));
        }
    }
    Ok(())
}

/// Borrow the dictionary for `make_frame_settings`: an owned `Raw` state is
/// re-borrowed as a shared slice so the temporary owning value is not moved.
pub(crate) fn logical_dictionary_state<'a>(state: &'a DictState<'a>) -> DictState<'a> {
    match state {
        DictState::Raw(Cow::Owned(b)) => DictState::Raw(Cow::Borrowed(b)),
        DictState::Raw(Cow::Borrowed(b)) => DictState::Raw(Cow::Borrowed(b)),
        DictState::Prepared(pp) => DictState::Prepared(pp),
        DictState::DecoderPrepared(pp) => DictState::DecoderPrepared(pp),
    }
}

/// Sets the maximum back-reference distance bound; rejects
/// `log > WINDOWLOG_MAX` (31 on 64-bit, 30 on 32-bit).
pub(crate) const fn set_window_log_max(
    slot: &mut Option<NonZeroU8>,
    log_distance: Option<NonZeroU8>,
) -> Result<(), Error> {
    if let Some(log) = log_distance
        && (log.get() as u32) > parameters::WINDOWLOG_MAX
    {
        return Err(Error::InvalidArgument("invalid window log max"));
    }
    *slot = log_distance;
    Ok(())
}

pub(crate) const fn check_pledged_size(pledged: Option<u64>, len: usize) -> Result<(), Error> {
    if let Some(pledged) = pledged
        && pledged != len as u64
    {
        return Err(Error::InvalidArgument(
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

/// Everything needed to build the `FrameSettings` for one chunk.
pub(crate) struct FrameSettingsInput<'a> {
    pub toggles: FrameToggles,
    pub pledged: Option<u64>,
    pub len: usize,
    pub dictionary: Option<DictState<'a>>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub strategy: Option<Strategy>,
    pub overrides: ParamOverrides,
}

/// Shared frame-settings constructor: computes the content size from the
/// content-size toggle and assembles the `FrameSettings`.
pub(crate) fn make_frame_settings(input: FrameSettingsInput<'_>) -> FrameSettings<'_> {
    FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: input.toggles.magicbytes,
        content_size: content_size_for(input.toggles.include_contentsize, input.pledged, input.len),
        dictionary: input.dictionary,
        dict_id: None,
        include_dictid: input.toggles.include_dictid,
        enable_ldm: input.enable_ldm,
        target_cblock_size: input.target_cblock_size,
        strategy: input.strategy,
        hash_log: input.overrides.hash_log,
        chain_log: input.overrides.chain_log,
        search_log: input.overrides.search_log,
        min_match: input.overrides.min_match,
        target_length: input.overrides.target_length,
        ldm_hash_log: input.overrides.ldm_hash_log,
        ldm_bucket_size_log: input.overrides.ldm_bucket_size_log,
        ldm_min_match: input.overrides.ldm_min_match,
        ldm_hash_rate_log: input.overrides.ldm_hash_rate_log,
    }
}

#[cfg(any(feature = "parallel", feature = "async"))]
/// Everything needed to encode one chunk: frame toggles, pledged size,
/// strategy, LDM override, target block size, dictionary snapshot, checksum
/// and level/window-log, plus the chunk bytes.
#[derive(Clone, Copy)]
pub(crate) struct ChunkEncodeCtx<'a> {
    pub chunk: &'a [u8],
    pub toggles: FrameToggles,
    pub pledged: Option<u64>,
    pub strategy: Option<Strategy>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub hash_log: Option<NonZeroU8>,
    pub chain_log: Option<NonZeroU8>,
    pub search_log: Option<NonZeroU8>,
    pub min_match: Option<MinMatch>,
    pub target_length: Option<u32>,
    pub ldm_hash_log: Option<NonZeroU8>,
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    pub ldm_min_match: Option<u32>,
    pub ldm_hash_rate_log: Option<NonZeroU8>,
    pub dictionary: Option<&'a (Arc<[u8]>, Option<NonZeroU32>)>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
}

#[cfg(any(feature = "parallel", feature = "async"))]
/// Shared chunker job: builds the frame settings inside the job closure,
/// then encodes `chunk` into `out`. Used by both the sync parallel path and
/// the async parallel wrapper.
pub(crate) fn encode_chunk<C: CancelCheck>(
    ctx: ChunkEncodeCtx<'_>,
    cancel: &C,
    workspace: &mut CompressWorkspace,
    blocks: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let ChunkEncodeCtx {
        chunk,
        toggles,
        pledged,
        strategy,
        enable_ldm,
        target_cblock_size,
        hash_log,
        chain_log,
        search_log,
        min_match,
        target_length,
        ldm_hash_log,
        ldm_bucket_size_log,
        ldm_min_match,
        ldm_hash_rate_log,
        dictionary,
        checksum,
        level,
        window_log,
    } = ctx;
    let chunk_len = chunk.len();
    let (dict_id, dictionary_state) = match dictionary {
        None => (None, None),
        Some((bytes, dict_id)) => (*dict_id, Some(DictState::Raw(Cow::Borrowed(bytes)))),
    };
    let mut settings = make_frame_settings(FrameSettingsInput {
        toggles,
        pledged,
        len: chunk_len,
        dictionary: dictionary_state,
        enable_ldm,
        target_cblock_size,
        strategy,
        overrides: ParamOverrides {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
        },
    });
    settings.dict_id = dict_id;
    encode_frame_into_out(
        FrameCoreInput {
            data: chunk,
            with_checksum: checksum,
            level,
            window_log,
            settings: &settings,
            dict_size: compress::dict_content_size(&settings),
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
    pub chunk: Arc<[u8]>,
    pub toggles: FrameToggles,
    pub pledged: Option<u64>,
    pub strategy: Option<Strategy>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<NonZeroU32>,
    pub hash_log: Option<NonZeroU8>,
    pub chain_log: Option<NonZeroU8>,
    pub search_log: Option<NonZeroU8>,
    pub min_match: Option<MinMatch>,
    pub target_length: Option<u32>,
    pub ldm_hash_log: Option<NonZeroU8>,
    pub ldm_bucket_size_log: Option<NonZeroU8>,
    pub ldm_min_match: Option<u32>,
    pub ldm_hash_rate_log: Option<NonZeroU8>,
    pub dictionary: Option<(Arc<[u8]>, Option<NonZeroU32>)>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: Option<NonZeroU8>,
    pub cancel: Arc<CancelFlag>,
}

#[cfg(feature = "parallel")]
/// Shared chunk-dispatch job: captures the owned chunk/dictionary/cancel and
/// runs `encode_chunk` on the claimed slot. Used by the sync parallel path
/// and the async parallel wrapper.
pub(crate) fn encode_chunk_job(
    ctx: ChunkEncodeJobCtx,
) -> impl FnOnce(&mut CompressWorkspace, &mut Vec<u8>, &mut Vec<u8>) -> Result<(), Error>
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
        hash_log,
        chain_log,
        search_log,
        min_match,
        target_length,
        ldm_hash_log,
        ldm_bucket_size_log,
        ldm_min_match,
        ldm_hash_rate_log,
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
                hash_log,
                chain_log,
                search_log,
                min_match,
                target_length,
                ldm_hash_log,
                ldm_bucket_size_log,
                ldm_min_match,
                ldm_hash_rate_log,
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
        /// `EnableLongDistanceMatching`, `TargetCBlockSize`, `Strategy`,
        /// `HashLog`, `ChainLog`, `SearchLog`, `MinMatch`, `TargetLength`,
        /// `LdmHashLog`, `LdmMinMatch`, `LdmBucketSizeLog`, `LdmHashRateLog`,
        /// `JobSize` and `OverlapSizeLog` (MT-only; silently ignored in the
        /// single-thread path). Multithreading is not a
        /// `CParameter`; use `multithread()` (the single public MT-toggle).
        ///
        /// # Errors
        ///
        /// Returns an error if the parameter is out of range or not implemented.
        pub fn set_parameter(
            &mut self,
            parameter: crate::parameters::CParameter,
        ) -> Result<(), Error> {
            crate::stream::apply_cparam(
                &mut crate::stream::EncoderParams {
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
                },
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
        ) -> Result<(), Error> {
            use crate::stream;
            stream::set_window_log_max(&mut self.window_log_max, log_distance)
        }
    };
}

pub(crate) use encoder_window_log_max_method;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::marker::PhantomData;
    // Compile-level wiring checks: the write-side Encoder must be reachable
    // via `stream::Encoder` (matching zstd-rs), and the read-side Encoder must
    // remain reachable via `stream::read::Encoder` (it is the Read-based
    // compressor, kept in the read side by design).

    fn write_encoder_type() -> PhantomData<Encoder<'static, Cursor<Vec<u8>>>> {
        PhantomData
    }

    fn read_encoder_type() -> PhantomData<read::Encoder<'static, Cursor<Vec<u8>>>> {
        PhantomData
    }

    #[test]
    fn write_encoder_is_reexported() {
        let _ = write_encoder_type();
    }

    #[test]
    fn read_encoder_stays_on_read_side() {
        let _ = read_encoder_type();
    }

    #[test]
    fn apply_dparam_window_log_max_zero_maps_to_27() {
        let mut window_log_max = None;
        let mut magicbytes = None;
        apply_dparam_to(
            &mut window_log_max,
            &mut magicbytes,
            DParameter::WindowLogMax(0),
        )
        .unwrap();
        assert_eq!(window_log_max, NonZeroU8::new(27));
        apply_dparam_to(
            &mut window_log_max,
            &mut magicbytes,
            DParameter::WindowLogMax(28),
        )
        .unwrap();
        assert_eq!(window_log_max, NonZeroU8::new(28));
        let max = parameters::WINDOWLOG_MAX;
        apply_dparam_to(
            &mut window_log_max,
            &mut magicbytes,
            DParameter::WindowLogMax(max),
        )
        .unwrap();
        assert_eq!(window_log_max, NonZeroU8::new(u8::try_from(max).unwrap()));
        let err = apply_dparam_to(
            &mut window_log_max,
            &mut magicbytes,
            DParameter::WindowLogMax(max + 1),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log max");
    }

    #[test]
    fn set_window_log_max_rejects_above_platform_max() {
        let max = parameters::WINDOWLOG_MAX;
        let max_u8 = u8::try_from(max).unwrap();
        let mut slot = None;
        set_window_log_max(&mut slot, NonZeroU8::new(max_u8)).unwrap();
        assert_eq!(slot, NonZeroU8::new(max_u8));
        let err = set_window_log_max(&mut slot, NonZeroU8::new(max_u8 + 1)).unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log max");
        set_window_log_max(&mut slot, None).unwrap();
        assert_eq!(slot, None);
    }

    fn window_log_after(log: u32) -> Result<Option<NonZeroU8>, Error> {
        let mut level = 3i32;
        let mut toggles = FrameToggles::default();
        let mut window_log = None;
        let mut enable_ldm = None;
        let mut target_cblock_size = None;
        let mut strategy = None;
        let mut hash_log = None;
        let mut chain_log = None;
        let mut search_log = None;
        let mut min_match = None;
        let mut target_length = None;
        let mut ldm_hash_log = None;
        let mut ldm_bucket_size_log = None;
        let mut ldm_min_match = None;
        let mut ldm_hash_rate_log = None;
        let mut job_size = None;
        let mut overlap_log = None;
        let result = {
            let mut params = EncoderParams {
                level: &mut level,
                toggles: &mut toggles,
                window_log: &mut window_log,
                enable_ldm: &mut enable_ldm,
                target_cblock_size: &mut target_cblock_size,
                strategy: &mut strategy,
                hash_log: &mut hash_log,
                chain_log: &mut chain_log,
                search_log: &mut search_log,
                min_match: &mut min_match,
                target_length: &mut target_length,
                ldm_hash_log: &mut ldm_hash_log,
                ldm_bucket_size_log: &mut ldm_bucket_size_log,
                ldm_min_match: &mut ldm_min_match,
                ldm_hash_rate_log: &mut ldm_hash_rate_log,
                job_size: &mut job_size,
                overlap_log: &mut overlap_log,
            };
            apply_cparam(&mut params, CParameter::WindowLog(log))
        };
        result.map(|()| window_log)
    }

    #[test]
    fn apply_cparam_window_log_zero_and_low_values() {
        assert_eq!(window_log_after(9).unwrap(), NonZeroU8::new(9));
        assert_eq!(window_log_after(1).unwrap(), NonZeroU8::new(1));
        assert_eq!(window_log_after(0).unwrap(), None);
        let max = parameters::WINDOWLOG_MAX;
        assert_eq!(
            window_log_after(max).unwrap(),
            NonZeroU8::new(u8::try_from(max).unwrap())
        );
        let err = window_log_after(max + 1).unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log");
    }
}
