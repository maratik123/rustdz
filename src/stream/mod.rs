//! Compress and decompress Zstd streams.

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
