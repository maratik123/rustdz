//! Bulk compressor.

use std::fmt;
use std::marker::PhantomData;
#[cfg(feature = "parallel")]
use std::sync::Arc;

use crate::cancel::CancelFlag;
use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::params::{WINDOWLOG_MAX, WINDOWLOG_MIN};
use crate::compress::{FrameSettings, encode_frame_into_buf, encode_frame_with_settings};
use crate::dict::{DictState, EncoderDictionary};
use crate::error::Error;
use crate::parameters::validate_level;

/// A bulk compressor.
#[expect(
    clippy::struct_excessive_bools,
    reason = "bulk wrapper mirrors the zstd-rs encoder parameter set (checksum/magic/contentsize/dictid)"
)]
pub struct Compressor<'a> {
    level: i32,
    window_log: Option<u32>,
    dictionary: Option<DictState<'a>>,
    checksum: bool,
    magicbytes: bool,
    include_contentsize: bool,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
    pledged_src_size: Option<u64>,
    nb_workers: Option<u32>,
    _marker: PhantomData<&'a [u8]>,
}

impl fmt::Debug for Compressor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compressor")
            .field("level", &self.level)
            .field("window_log", &self.window_log)
            .field("dictionary", &self.dictionary)
            .field("checksum", &self.checksum)
            .field("magicbytes", &self.magicbytes)
            .finish_non_exhaustive()
    }
}

impl Default for Compressor<'static> {
    fn default() -> Self {
        Self {
            level: crate::DEFAULT_COMPRESSION_LEVEL,
            window_log: None,
            dictionary: None,
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            nb_workers: None,
            _marker: PhantomData,
        }
    }
}

impl Compressor<'static> {
    /// Creates a new zstd compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range
    /// ([`crate::compression_level_range()`]).
    pub fn new(level: i32) -> Result<Self, Error> {
        validate_level(level)?;
        Ok(Self {
            level,
            window_log: None,
            dictionary: None,
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            nb_workers: None,
            _marker: PhantomData,
        })
    }
}

impl<'a> Compressor<'a> {
    /// Creates a new zstd compressor, using the given dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// dictionary cannot be used.
    pub fn with_dictionary(level: i32, dictionary: &'a [u8]) -> Result<Self, Error> {
        validate_level(level)?;
        validate_raw_dict(dictionary)?;
        Ok(Self {
            level,
            window_log: None,
            dictionary: Some(DictState::RawBorrowed(dictionary)),
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            nb_workers: None,
            _marker: PhantomData,
        })
    }

    /// Creates a new compressor using an existing `EncoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range.
    pub fn with_prepared_dictionary<'b>(
        dictionary: &'a EncoderDictionary<'b>,
    ) -> Result<Self, Error>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        Ok(Self {
            level: dictionary.level(),
            window_log: None,
            dictionary: Some(DictState::Prepared(dictionary)),
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            nb_workers: None,
            _marker: PhantomData,
        })
    }

    /// Changes the compression level used by this compressor.
    ///
    /// *This will clear any dictionary previously registered.*
    ///
    /// If you want to keep the existing dictionary, you will need to pass it again to
    /// `Self::set_dictionary` instead of using this method.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range
    /// ([`crate::compression_level_range()`]).
    pub fn set_compression_level(&mut self, level: i32) -> Result<(), Error> {
        validate_level(level)?;
        self.level = level;
        self.dictionary = None;
        Ok(())
    }

    /// Changes the window log used by this compressor (overrides the default).
    ///
    /// # Errors
    ///
    /// Returns an error if the window log is outside [10, 31] (`ZSTD_WINDOWLOG_MIN`/`MAX`).
    pub fn window_log(&mut self, window_log: u32) -> Result<(), Error> {
        if !(WINDOWLOG_MIN..=WINDOWLOG_MAX).contains(&window_log) {
            return Err(Error::InvalidArgument("invalid window log"));
        }
        self.window_log = Some(window_log);
        Ok(())
    }

    /// Changes the dictionary and compression level used by this compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// dictionary cannot be used.
    pub fn set_dictionary(&mut self, level: i32, dictionary: &'a [u8]) -> Result<(), Error> {
        validate_level(level)?;
        validate_raw_dict(dictionary)?;
        self.level = level;
        self.dictionary = Some(DictState::RawBorrowed(dictionary));
        Ok(())
    }

    /// Changes the dictionary used by this compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the prepared dictionary's level is invalid.
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        dictionary: &'a EncoderDictionary<'b>,
    ) -> Result<(), Error>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        self.level = dictionary.level();
        self.dictionary = Some(DictState::Prepared(dictionary));
        Ok(())
    }

    fn settings_for(
        &self,
        source_len: u64,
        dictionary: Option<DictState<'a>>,
    ) -> FrameSettings<'a> {
        FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: Some(self.magicbytes),
            content_size: if self.include_contentsize {
                Some(self.pledged_src_size.unwrap_or(source_len))
            } else {
                None
            },
            dictionary,
            dict_id: None,
            include_dictid: self.include_dictid,
            enable_ldm: self.enable_ldm,
            target_cblock_size: self.target_cblock_size,
            strategy: self.strategy,
        }
    }

    fn settings_for_self(&self, source_len: u64) -> FrameSettings<'a> {
        self.settings_for(source_len, self.dictionary.clone())
    }

    fn settings_for_prefix(&self, source_len: u64, prefix: &'a [u8]) -> FrameSettings<'a> {
        self.settings_for(source_len, Some(DictState::RawBorrowed(prefix)))
    }

    /// Compresses a block of data and returns the compressed result.
    ///
    /// The level controls the core encoder's parameters (hash table bits,
    /// minimum match length); a level of `0` also uses zstd's default
    /// (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        self.check_pledged_size(data.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            return self.mt_compress(data, n_workers);
        }
        encode_frame_with_settings(
            data,
            self.checksum,
            self.level,
            self.window_log.unwrap_or(0),
            &self.settings_for_self(data.len() as u64),
            CancelFlag::NEVER,
        )
    }

    fn mt_compress(&self, data: &[u8], n_workers: u32) -> Result<Vec<u8>, Error> {
        let window_log = self.window_log.unwrap_or(0).cast_signed();
        #[cfg(feature = "parallel")]
        let frame = {
            let cancel = Arc::new(CancelFlag::new());
            crate::compress::mt::mt_encode(data, window_log, self.level, n_workers, None, &cancel)?
        };
        #[cfg(not(feature = "parallel"))]
        let frame = crate::compress::mt::mt_encode(
            data,
            window_log,
            self.level,
            n_workers,
            &CancelFlag::NEVER,
        )?;
        Ok(frame)
    }

    /// Compresses a single block of data to the given destination buffer.
    ///
    /// Returns the number of bytes written, or an error if the destination
    /// is too small (or the data cannot be encoded).
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or encoding fails.
    pub fn compress_to_buffer<C: crate::write_buf::WriteBuf + ?Sized>(
        &mut self,
        source: &[u8],
        destination: &mut C,
    ) -> Result<usize, Error> {
        self.check_pledged_size(source.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(source, n_workers)?;
            destination.write_bytes(0, &frame)?;
            return Ok(frame.len());
        }
        encode_frame_into_buf(
            source,
            self.checksum,
            self.level,
            self.window_log.unwrap_or(0),
            &self.settings_for_self(source.len() as u64),
            destination,
            CancelFlag::NEVER,
        )
    }

    /// Compresses a block of data with `prefix` as its single-use dictionary,
    /// into the given destination buffer.
    ///
    /// The prefix is used as a raw reference window for this call and is not
    /// persisted in the compressor; a prepared dictionary previously set on
    /// the compressor is set aside for this call and used again afterwards.
    /// The prefix is not recorded in the frame (raw-dictionary framing).
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or encoding fails.
    pub fn compress_to_buffer_with_prefix<C: crate::write_buf::WriteBuf + ?Sized>(
        &mut self,
        source: &[u8],
        destination: &mut C,
        prefix: &[u8],
    ) -> Result<usize, Error> {
        self.check_pledged_size(source.len() as u64)?;
        let source_len = source.len() as u64;
        encode_frame_into_buf(
            source,
            self.checksum,
            self.level,
            self.window_log.unwrap_or(0),
            &self.settings_for_prefix(source_len, prefix),
            destination,
            CancelFlag::NEVER,
        )
    }

    /// Compresses a block of data with `prefix` as its single-use dictionary,
    /// and returns the compressed result.
    ///
    /// See [`Compressor::compress_to_buffer_with_prefix()`].
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress_with_prefix(&mut self, data: &[u8], prefix: &[u8]) -> Result<Vec<u8>, Error> {
        self.check_pledged_size(data.len() as u64)?;
        let data_len = data.len() as u64;
        encode_frame_with_settings(
            data,
            self.checksum,
            self.level,
            self.window_log.unwrap_or(0),
            &self.settings_for_prefix(data_len, prefix),
            CancelFlag::NEVER,
        )
    }

    /// Sets a compression parameter for this compressor.
    ///
    /// Applied parameters: `CompressionLevel`, `WindowLog`, `ChecksumFlag`,
    /// `ContentSizeFlag`, `Format`, `DictIdFlag`, `EnableLongDistanceMatching`, `TargetCBlockSize` and `Strategy`.
    /// Other variants return `InvalidArgument`.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range or not implemented.
    pub fn set_parameter(&mut self, parameter: crate::parameters::CParameter) -> Result<(), Error> {
        match parameter {
            crate::parameters::CParameter::CompressionLevel(level) => {
                validate_level(level)?;
                self.level = level;
            }
            crate::parameters::CParameter::WindowLog(log) => {
                if !(WINDOWLOG_MIN..=WINDOWLOG_MAX).contains(&log) {
                    return Err(Error::InvalidArgument("invalid window log"));
                }
                self.window_log = Some(log);
            }
            crate::parameters::CParameter::ChecksumFlag(enabled) => self.checksum = enabled,
            crate::parameters::CParameter::ContentSizeFlag(enabled) => {
                self.include_contentsize = enabled;
            }
            crate::parameters::CParameter::Format(format) => {
                self.magicbytes = matches!(format, crate::parameters::FrameFormat::One);
            }
            crate::parameters::CParameter::DictIdFlag(enabled) => self.include_dictid = enabled,
            crate::parameters::CParameter::EnableLongDistanceMatching(enabled) => {
                self.enable_ldm = Some(enabled);
            }
            crate::parameters::CParameter::TargetCBlockSize(size) => {
                self.target_cblock_size = if size == 0 { None } else { Some(size) };
            }
            crate::parameters::CParameter::Strategy(strategy) => self.strategy = Some(strategy),
            _ => {
                return Err(Error::InvalidArgument("parameter not implemented"));
            }
        }
        Ok(())
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is stored; if it does not match the actual size of
    /// the data being compressed, an error is returned (bulk analog of the
    /// stream-side mismatch error).
    ///
    /// Giving a `None` size means the size is unknown (this is the default).
    ///
    /// # Errors
    ///
    /// Returns an error if the size is invalid.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) -> Result<(), Error> {
        self.pledged_src_size = size;
        Ok(())
    }

    /// Errors if a pledged size was set and the actual size differs
    /// (bulk analog of the stream-side size mismatch error).
    const fn check_pledged_size(&self, len: u64) -> Result<(), Error> {
        if let Some(pledged) = self.pledged_src_size
            && pledged != len
        {
            return Err(Error::InvalidArgument(
                "pledged size does not match actual size",
            ));
        }
        Ok(())
    }

    /// Controls whether zstd should include a content checksum at the end
    /// of each frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_checksum(&mut self, include_checksum: bool) -> Result<(), Error> {
        self.checksum = include_checksum;
        Ok(())
    }

    /// Enables multithreaded compression.
    ///
    /// `n_workers == 1` dispatches MT-sliced jobs with the sequential executor
    /// (byte-exact with the `-T1` fixtures); `n_workers == 0` uses
    /// `available_parallelism()`, `n_workers > 1` uses `n_workers`. Worker
    /// dispatch uses the `rayon` feature's `RayonExecutor` when available,
    /// otherwise the sequential executor (same MT-slicing either way). The MT
    /// path ignores the checksum flag (cross-job checksum is not yet
    /// implemented) and is used for the plain `compress` / `compress_to_buffer`
    /// paths only; prefix variants keep the plain path.
    ///
    /// # Errors
    ///
    /// Never returns an error.
    pub const fn multithread(&mut self, n_workers: u32) -> Result<(), Error> {
        self.nb_workers = Some(n_workers);
        Ok(())
    }

    /// Enables or disables storing of the dict id.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_dictid(&mut self, include_dictid: bool) -> Result<(), Error> {
        self.include_dictid = include_dictid;
        Ok(())
    }

    /// Enables or disables storing of the contentsize.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_contentsize(&mut self, include_contentsize: bool) -> Result<(), Error> {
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
    pub const fn long_distance_matching(
        &mut self,
        long_distance_matching: bool,
    ) -> Result<(), Error> {
        self.enable_ldm = Some(long_distance_matching);
        Ok(())
    }

    /// Sets the target size for compressed blocks.
    ///
    /// A lower block size may result in slightly lower speed (~2%) and compression ratio
    /// (~0.1%), but may decrease end-to-end latency in low-bandwidth environments.
    /// No value, or a value of zero, results in no constraint for the block sizes.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn set_target_cblock_size(&mut self, target_size: Option<u32>) -> Result<(), Error> {
        self.target_cblock_size = target_size;
        Ok(())
    }

    /// Enables or disables the magic bytes at the beginning of each frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) -> Result<(), Error> {
        self.magicbytes = include_magicbytes;
        Ok(())
    }
}

fn validate_raw_dict(dictionary: &[u8]) -> Result<(), Error> {
    // Reuse the encoder-dict validation path: raw content is accepted, a
    // corrupt full-dict header is rejected.
    EncoderDictionary::try_new(dictionary, 0)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::header::parse::parse_header;
    use std::assert_matches;

    #[test]
    fn raw_dict_frame_has_no_dict_id() {
        let mut c = Compressor::with_dictionary(3, b"raw prefix, no magic").unwrap();
        let data = b"hello world";
        let frame = c.compress(data).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn prepared_dict_frame_has_dict_id() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        let data = b"hello world";
        let frame = c.compress(data).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0x1234_5678));
    }

    #[test]
    fn with_dictionary_rejects_invalid_level_and_corrupt_header() {
        assert!(Compressor::with_dictionary(23, b"dict").is_err());
        assert!(Compressor::with_dictionary(3, &0xEC30_A437u32.to_le_bytes()).is_err());
        // magic + dictID with no entropy tables is a corrupt header
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0xEC30_A437u32.to_le_bytes());
        bytes.extend_from_slice(&0x42u32.to_le_bytes());
        assert!(Compressor::with_dictionary(3, &bytes).is_err());
    }

    #[test]
    fn window_log_validates_range() {
        let mut c = Compressor::new(3).unwrap();
        assert!(c.window_log(9).is_err());
        assert!(c.window_log(32).is_err());
        assert!(c.window_log(10).is_ok());
        assert!(c.window_log(31).is_ok());
    }

    #[test]
    fn window_log_feeds_compress() {
        let mut c = Compressor::new(3).unwrap();
        c.window_log(14).unwrap();
        let a = c.compress(&vec![0x42u8; 40_000]).unwrap();
        let mut c2 = Compressor::new(3).unwrap(); // default (no override)
        let b = c2.compress(&vec![0x42u8; 40_000]).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn set_compression_level_clears_dictionary() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        c.set_compression_level(5).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn set_parameter_checksum_flag_roundtrip() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::ChecksumFlag(true))
            .unwrap();
        let frame = c.compress(b"hello world").unwrap();
        assert!(frame.len() > 4 + 4); // magic + header + content + 4-byte checksum
        let mut c2 = Compressor::new(3).unwrap();
        c2.set_parameter(crate::parameters::CParameter::ChecksumFlag(false))
            .unwrap();
        let frame2 = c2.compress(b"hello world").unwrap();
        let r = &frame2[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(!header.checksum);
    }

    #[test]
    fn set_parameter_content_size_flag_roundtrip() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::ContentSizeFlag(false))
            .unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.content_size.is_none());
    }

    #[test]
    fn set_parameter_format_magicless_omits_magic() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::Format(
            crate::parameters::FrameFormat::Magicless,
        ))
        .unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let (header, _) = parse_header(&frame[..]).unwrap();
        assert_eq!(header.content_size, Some(11));
    }

    #[test]
    fn set_parameter_compression_level_and_window_log_ok() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::CompressionLevel(5))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::WindowLog(12))
            .unwrap();
        let frame = c.compress(b"hello world").unwrap();
        assert!(frame.len() > 4);
    }

    #[test]
    fn set_parameter_unsupported_variants_return_error() {
        let mut c = Compressor::new(3).unwrap();
        let err = c
            .set_parameter(crate::parameters::CParameter::NbWorkers(4))
            .unwrap_err();
        assert_matches!(err, Error::InvalidArgument(_));
        assert_eq!(
            err.to_string(),
            "invalid argument: parameter not implemented"
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
                true
            ))
            .is_ok()
        );
    }

    #[test]
    fn set_pledged_src_size_mismatch_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_pledged_src_size(Some(42)).unwrap();
        let frame = c.compress(b"hello world");
        assert!(frame.is_err());
        c.set_pledged_src_size(Some(11)).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.content_size, Some(11));
        c.set_pledged_src_size(None).unwrap();
        let _ = c.compress(b"hello world").unwrap();
    }

    #[test]
    fn include_checksum_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_checksum(true).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.checksum);
    }

    #[test]
    fn include_contentsize_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_contentsize(false).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.content_size.is_none());
    }

    #[test]
    fn include_magicbytes_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let (header, _) = parse_header(&frame[..]).unwrap();
        assert_eq!(header.content_size, Some(11));
        let mut c2 = Compressor::new(3).unwrap();
        c2.include_magicbytes(true).unwrap();
        let frame2 = c2.compress(b"hello world").unwrap();
        assert_eq!(&frame2[..4], &[0x28, 0xB5, 0x2F, 0xFD][..]);
    }

    #[test]
    fn include_dictid_applied() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        c.include_dictid(false).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
        c.include_dictid(true).unwrap();
        let frame2 = c.compress(b"hello world").unwrap();
        let r2 = &frame2[4..];
        let (header2, _) = parse_header(r2).unwrap();
        assert_eq!(header2.dict_id, Some(0x1234_5678));
    }

    #[test]
    fn long_distance_matching_ok_and_roundtrips() {
        // Level 15 uses BtUltra2 strategy with a default window log of 22
        // (LDM off by default); forcing LDM on must still emit a valid frame.
        let mut c = Compressor::new(15).unwrap();
        c.long_distance_matching(true).unwrap();
        let mut data = Vec::new();
        for i in 0..4096usize / 64 {
            data.extend_from_slice(
                format!("line {i:06}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
            );
        }
        data.truncate(4096);
        let frame = c.compress(&data).unwrap();
        assert!(frame.len() > 4);
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
        let mut c2 = Compressor::new(15).unwrap();
        c2.long_distance_matching(false).unwrap();
        let frame2 = c2.compress(&data).unwrap();
        assert!(frame2.len() > 4);
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame2,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_enable_long_distance_matching_ok() {
        let mut c = Compressor::new(15).unwrap();
        c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
            true,
        ))
        .unwrap();
        let frame = c.compress(&vec![0xAB; 1024usize]).unwrap();
        assert!(frame.len() > 4);
    }

    #[test]
    fn set_target_cblock_size_splits_into_blocks_roundtrip() {
        let mut c = Compressor::new(3).unwrap();
        c.set_target_cblock_size(Some(1024)).unwrap();
        let mut data = Vec::new();
        for i in 0..150_000u32 {
            data.push(u8::try_from(i % 251).unwrap());
        }
        let frame = c.compress(&data).unwrap();
        let r = &frame[4..];
        let (header, mut rest) = parse_header(r).unwrap();
        let mut blocks = 0usize;
        loop {
            let (block, next) =
                crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
            blocks += 1;
            if block.kind == crate::decompress::block::BlockKind::Raw {
                assert!(
                    block.size <= 1024,
                    "raw block size {} exceeds target 1024",
                    block.size
                );
            }
            let body = match block.kind {
                crate::decompress::block::BlockKind::Rle => 1,
                _ => block.size as usize,
            };
            rest = &next[body..];
            if block.last_block {
                break;
            }
        }
        assert!(blocks >= 90, "expected ~145 blocks, got {blocks}");
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_target_cblock_size_none_unchanged() {
        let mut c = Compressor::new(3).unwrap();
        c.set_target_cblock_size(None).unwrap();
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = c.compress(&data).unwrap();
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_target_cblock_size_ok() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::TargetCBlockSize(1024))
            .unwrap();
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = c.compress(&data).unwrap();
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);

        // Zero maps to no constraint and is accepted.
        let mut c2 = Compressor::new(3).unwrap();
        c2.set_parameter(crate::parameters::CParameter::TargetCBlockSize(0))
            .unwrap();
        let frame2 = c2.compress(&data).unwrap();
        assert!(frame2.len() > 4);
    }

    #[test]
    fn set_parameter_strategy_btultra_roundtrips() {
        let data: Vec<u8> = (0..4096usize)
            .map(|i| u8::try_from(i % 43).unwrap())
            .collect();
        let mut c = Compressor::new(7).unwrap(); // default strategy: Lazy2
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::BtUltra,
        ))
        .unwrap();
        let frame = c.compress(&data).unwrap();
        // Valid frame; strategy was applied (does not error).
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_strategy_greedy_roundtrips() {
        let data: Vec<u8> = (0..4096usize)
            .map(|i| u8::try_from(i % 43).unwrap())
            .collect();
        let mut c = Compressor::new(7).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::Greedy,
        ))
        .unwrap();
        let frame = c.compress(&data).unwrap();
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_strategy_unsupported_none() {
        // Strategy is applied for every variant; the core dispatches all 9.
        let data: Vec<u8> = (0..2048usize)
            .map(|i| u8::try_from(i % 43).unwrap())
            .collect();
        for strategy in [
            crate::parameters::Strategy::Fast,
            crate::parameters::Strategy::DFast,
            crate::parameters::Strategy::Greedy,
            crate::parameters::Strategy::Lazy,
            crate::parameters::Strategy::Lazy2,
            crate::parameters::Strategy::BtLazy2,
            crate::parameters::Strategy::BtOpt,
            crate::parameters::Strategy::BtUltra,
            crate::parameters::Strategy::BtUltra2,
        ] {
            let mut c = Compressor::new(3).unwrap();
            c.set_parameter(crate::parameters::CParameter::Strategy(strategy))
                .unwrap();
            let frame = c.compress(&data).unwrap();
            let mut out = Vec::new();
            crate::decompress::frame::decompress_frame_with_dict(
                &frame,
                &mut out,
                None,
                None,
                None,
                None,
                CancelFlag::NEVER,
            )
            .unwrap();
            assert_eq!(out, data);
        }
    }

    #[test]
    fn multithread_sets_workers_and_encodes() {
        let data = b"multithread routing smoke data".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.multithread(1).unwrap();
        let frame = c.compress(&data).unwrap();
        let (header, _) = parse_header(&frame[4..]).unwrap();
        assert_eq!(header.content_size, Some(data.len() as u64));
    }

    #[test]
    fn multithread_tier3_roundtrips() {
        let data = b"tier3 roundtrip fixture segment".repeat(3000);
        let mut m = Compressor::new(3).unwrap();
        m.multithread(0).unwrap();
        let frame = m.compress(&data).unwrap();
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn multithread_tier1_roundtrips() {
        let data = b"hello world, this is a multithread roundtrip fixture data".repeat(200);
        let mut m = Compressor::new(3).unwrap();
        m.multithread(1).unwrap();
        let frame = m.compress(&data).unwrap();
        let mut out = Vec::new();
        crate::decompress::frame::decompress_frame_with_dict(
            &frame,
            &mut out,
            None,
            None,
            None,
            None,
            CancelFlag::NEVER,
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn compress_with_prefix_uses_prefix_as_dictionary() {
        let mut c = Compressor::new(3).unwrap();
        let data = b"some data sharing content with the prefix";
        let prefix = b"prefix shared content";
        let frame = c.compress_with_prefix(data, prefix).unwrap();
        // Frame produced; raw prefix carries no dict id (raw-dictionary framing).
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn compress_to_buffer_with_prefix_matches_compress_with_prefix() {
        let mut c = Compressor::new(3).unwrap();
        let data = b"some data sharing content with the prefix";
        let prefix = b"prefix shared content";
        let mut buf = vec![0u8; 4096];
        let n = c
            .compress_to_buffer_with_prefix(data, &mut buf, prefix)
            .unwrap();
        let frame = &buf[..n];
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn compress_with_prefix_restores_dictionary_state() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        c.compress_with_prefix(b"hello world", b"prefix").unwrap();
        // prepared dictionary is restored after the call
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0x1234_5678));
    }
}
