//! Compress and decompress Zstd streams.

/// Mutable view over the parameter-bearing fields of a stream encoder.
/// Lets `apply_cparam` be shared between the read-side and write-side encoders.
pub(crate) struct EncoderParams<'a> {
    pub level: &'a mut i32,
    pub checksum: &'a mut bool,
    pub magicbytes: &'a mut bool,
    pub include_contentsize: &'a mut bool,
    pub include_dictid: &'a mut bool,
    pub window_log: &'a mut u32,
    pub enable_ldm: &'a mut Option<bool>,
    pub target_cblock_size: &'a mut Option<u32>,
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
            *params.window_log = log;
        }
        crate::parameters::CParameter::ChecksumFlag(enabled) => *params.checksum = enabled,
        crate::parameters::CParameter::ContentSizeFlag(enabled) => {
            *params.include_contentsize = enabled;
        }
        crate::parameters::CParameter::Format(format) => {
            *params.magicbytes = matches!(format, crate::parameters::FrameFormat::One);
        }
        crate::parameters::CParameter::DictIdFlag(enabled) => {
            *params.include_dictid = enabled;
        }
        crate::parameters::CParameter::EnableLongDistanceMatching(enabled) => {
            *params.enable_ldm = Some(enabled);
        }
        crate::parameters::CParameter::TargetCBlockSize(size) => {
            *params.target_cblock_size = if size == 0 { None } else { Some(size) };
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

/// Mutable view over the parameter-bearing fields of a stream decoder.
pub(crate) struct DecoderParams<'a> {
    pub window_log_max: &'a mut Option<u32>,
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
            *params.window_log_max = Some(log);
        }
        crate::parameters::DParameter::Format(format) => {
            *params.magicbytes = Some(matches!(format, crate::parameters::FrameFormat::One));
        }
    }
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
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the encoder-side settings fields; a single settings bundle is assembled one call per frame"
)]
pub(crate) const fn make_frame_settings(
    magicbytes: bool,
    include_contentsize: bool,
    include_dictid: bool,
    pledged: Option<u64>,
    len: usize,
    dictionary: Option<crate::dict::DictState<'_>>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
) -> crate::compress::FrameSettings<'_> {
    frame_settings(
        magicbytes,
        content_size_for(include_contentsize, pledged, len),
        dictionary,
        include_dictid,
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
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
) -> crate::compress::FrameSettings<'_> {
    crate::compress::FrameSettings {
        block_size_max: crate::compress::DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: Some(magicbytes),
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
pub use self::write::{AutoFinishEncoder, Encoder};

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
