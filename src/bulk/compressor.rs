//! Bulk compressor.

use crate::cancel::NeverCancelled;
use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::mt::{MtSaltPool, resolve_worker_count};
use crate::compress::params::{WINDOWLOG_MAX, WINDOWLOG_MIN};
use crate::compress::{FrameCoreInput, FrameSettings, dict_content_size, encode_frame_into_out};
use crate::dict::{DictState, EncoderDictionary, validate};
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters::validate_level;
use crate::workspace::CompressWorkspace;
use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU8;
use std::num::NonZeroU32;
use std::sync::Arc;

/// A bulk compressor.
pub struct Compressor<'a> {
    level: i32,
    window_log: Option<NonZeroU8>,
    dictionary: Option<DictState<'a>>,
    toggles: FrameToggles,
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
    pledged_src_size: Option<u64>,
    nb_workers: Option<NonZeroU32>,
    workspace: CompressWorkspace,
    /// Persistent MT salt pool: each MT job's `CCtx` salt/entropy, advanced
    /// on each `mt_compress` call like the C `mtctx` `CCtx` pool.
    mt_salt_pool: Arc<MtSaltPool>,
    blocks: Vec<u8>,
    out: Vec<u8>,
}

impl fmt::Debug for Compressor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compressor")
            .field("level", &self.level)
            .field("window_log", &self.window_log)
            .field("dictionary", &self.dictionary)
            .field("checksum", &self.toggles.checksum)
            .field("magicbytes", &self.toggles.magicbytes)
            .finish_non_exhaustive()
    }
}

impl Default for Compressor<'static> {
    fn default() -> Self {
        Self {
            level: crate::DEFAULT_COMPRESSION_LEVEL,
            window_log: None,
            dictionary: None,
            toggles: FrameToggles::default(),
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
            pledged_src_size: None,
            nb_workers: None,
            workspace: CompressWorkspace::new(),
            mt_salt_pool: Arc::new(MtSaltPool::new()),
            blocks: Vec::new(),
            out: Vec::new(),
        }
    }
}

fn encode_frame(
    input: FrameCoreInput<'_, NeverCancelled>,
    workspace: &mut CompressWorkspace,
    blocks: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    encode_frame_into_out(input, workspace, blocks, out)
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
            ..Self::default()
        })
    }
}

impl<'a> Compressor<'a> {
    fn frame_input(
        &self,
        data: &'a [u8],
        settings: &'a FrameSettings,
    ) -> FrameCoreInput<'a, NeverCancelled> {
        FrameCoreInput {
            data,
            with_checksum: self.toggles.checksum,
            level: self.level,
            window_log: self.window_log,
            settings,
            dict_size: dict_content_size(settings),
            cancel: NeverCancelled,
            sub_chunk_size: None,
            job_last: true,
            job_first: true,
        }
    }

    /// Creates a new zstd compressor, using the given dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// dictionary cannot be used.
    pub fn with_dictionary(level: i32, dictionary: &'a [u8]) -> Result<Self, Error> {
        validate_level(level)?;
        let _ = validate(dictionary)?;
        Ok(Self {
            level,
            dictionary: Some(DictState::Raw(Cow::Borrowed(dictionary))),
            ..Compressor::default()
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
            dictionary: Some(DictState::Prepared(dictionary)),
            ..Compressor::default()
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
    pub fn window_log(&mut self, window_log: Option<NonZeroU8>) -> Result<(), Error> {
        if let Some(log) = window_log
            && !(WINDOWLOG_MIN..=WINDOWLOG_MAX).contains(&u32::from(log.get()))
        {
            return Err(Error::InvalidArgument("invalid window log"));
        }
        self.window_log = window_log;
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
        let _ = validate(dictionary)?;
        self.level = level;
        self.dictionary = Some(DictState::Raw(Cow::Borrowed(dictionary)));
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
            magicbytes: self.toggles.magicbytes,
            content_size: if self.toggles.include_contentsize {
                Some(self.pledged_src_size.unwrap_or(source_len))
            } else {
                None
            },
            dictionary,
            dict_id: None,
            include_dictid: self.toggles.include_dictid,
            enable_ldm: self.enable_ldm,
            target_cblock_size: self.target_cblock_size,
            strategy: self.strategy,
            hash_log: self.hash_log,
            chain_log: self.chain_log,
            search_log: self.search_log,
            min_match: self.min_match,
            target_length: self.target_length,
            ldm_hash_log: self.ldm_hash_log,
            ldm_bucket_size_log: self.ldm_bucket_size_log,
            ldm_min_match: self.ldm_min_match,
            ldm_hash_rate_log: self.ldm_hash_rate_log,
        }
    }

    fn settings_for_self(&self, source_len: u64) -> FrameSettings<'a> {
        self.settings_for(source_len, self.dictionary.clone())
    }

    fn settings_for_prefix(&self, source_len: u64, prefix: &'a [u8]) -> FrameSettings<'a> {
        self.settings_for(source_len, Some(DictState::Raw(Cow::Borrowed(prefix))))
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
            return self.mt_compress(data, n_workers.get());
        }
        let settings = self.settings_for_self(data.len() as u64);
        let input = self.frame_input(data, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        Ok(self.out.clone())
    }

    /// Compresses `src` into `dst`, reusing `self.workspace` and `dst.capacity()`.
    ///
    /// `dst` is cleared first; on success its length is the number of
    /// compressed bytes. The same `dst` buffer may be reused across calls.
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded (or the pledged size mismatches).
    pub fn compress_into_vec(&mut self, src: &[u8], dst: &mut Vec<u8>) -> Result<usize, Error> {
        self.check_pledged_size(src.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(src, n_workers.get())?;
            dst.clear();
            dst.extend_from_slice(&frame);
            return Ok(dst.len());
        }
        dst.clear();
        let settings = self.settings_for_self(src.len() as u64);
        let input = self.frame_input(src, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, dst)?;
        Ok(dst.len())
    }

    /// Compresses `src` into the provided slice.
    ///
    /// # Errors
    ///
    /// Returns `Error::DestinationTooSmall` if `dst` is too small, or an error
    /// if the data cannot be encoded.
    pub fn compress_to_slice(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        self.check_pledged_size(src.len() as u64)?;
        if let Some(n_workers) = self.nb_workers {
            let frame = self.mt_compress(src, n_workers.get())?;
            if dst.len() < frame.len() {
                return Err(Error::DestinationTooSmall);
            }
            dst[..frame.len()].copy_from_slice(&frame);
            return Ok(frame.len());
        }
        let settings = self.settings_for_self(src.len() as u64);
        let input = self.frame_input(src, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        if dst.len() < self.out.len() {
            return Err(Error::DestinationTooSmall);
        }
        dst[..self.out.len()].copy_from_slice(&self.out);
        Ok(self.out.len())
    }

    fn mt_compress(&self, data: &[u8], n_workers: u32) -> Result<Vec<u8>, Error> {
        let opts = crate::compress::mt::mt_opts_from_encoder(self)?;
        #[cfg(feature = "parallel")]
        let frame = {
            let cancel = Arc::default();
            crate::compress::mt::mt_encode_with_pool(
                data,
                &opts,
                n_workers,
                None,
                &cancel,
                &self.mt_salt_pool,
            )?
        };
        #[cfg(not(feature = "parallel"))]
        let frame = crate::compress::mt::mt_encode_with_pool(
            data,
            &opts,
            n_workers,
            NeverCancelled,
            &self.mt_salt_pool,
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
            let frame = self.mt_compress(source, n_workers.get())?;
            destination.write_bytes(0, &frame)?;
            return Ok(frame.len());
        }
        let settings = self.settings_for_self(source.len() as u64);
        let input = self.frame_input(source, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        destination.write_bytes(0, &self.out)?;
        Ok(self.out.len())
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
        prefix: &'a [u8],
    ) -> Result<usize, Error> {
        self.check_pledged_size(source.len() as u64)?;
        let source_len = source.len() as u64;
        let settings = self.settings_for_prefix(source_len, prefix);
        let input = self.frame_input(source, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        destination.write_bytes(0, &self.out)?;
        Ok(self.out.len())
    }

    /// Compresses a block of data with `prefix` as its single-use dictionary,
    /// and returns the compressed result.
    ///
    /// See [`Compressor::compress_to_buffer_with_prefix()`].
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress_with_prefix(
        &mut self,
        data: &[u8],
        prefix: &'a [u8],
    ) -> Result<Vec<u8>, Error> {
        self.check_pledged_size(data.len() as u64)?;
        let data_len = data.len() as u64;
        let settings = self.settings_for_prefix(data_len, prefix);
        let input = self.frame_input(data, &settings);
        encode_frame(input, &mut self.workspace, &mut self.blocks, &mut self.out)?;
        Ok(self.out.clone())
    }

    /// Sets a compression parameter for this compressor.
    ///
    /// Applied parameters: `CompressionLevel`, `WindowLog`, `ChecksumFlag`,
    /// `ContentSizeFlag`, `Format`, `DictIdFlag`, `EnableLongDistanceMatching`, `TargetCBlockSize`, `Strategy`,
    /// `HashLog`, `ChainLog`, `SearchLog`, `MinMatch`, `TargetLength`,
    /// `LdmHashLog`, `LdmMinMatch`, `LdmBucketSizeLog`, `LdmHashRateLog`,
    /// `JobSize` and `OverlapSizeLog` (MT-only; silently ignored in the
    /// single-thread path). Multithreading is not a
    /// `CParameter`; use `multithread()` (the single public MT-toggle).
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
                self.window_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::ChecksumFlag(enabled) => self.toggles.checksum = enabled,
            crate::parameters::CParameter::ContentSizeFlag(enabled) => {
                self.toggles.include_contentsize = enabled;
            }
            crate::parameters::CParameter::Format(format) => {
                self.toggles.magicbytes = matches!(format, crate::parameters::FrameFormat::One);
            }
            crate::parameters::CParameter::DictIdFlag(enabled) => {
                self.toggles.include_dictid = enabled;
            }
            crate::parameters::CParameter::EnableLongDistanceMatching(enabled) => {
                self.enable_ldm = Some(enabled);
            }
            crate::parameters::CParameter::TargetCBlockSize(size) => {
                self.target_cblock_size = NonZeroU32::new(size);
            }
            crate::parameters::CParameter::Strategy(strategy) => self.strategy = Some(strategy),
            crate::parameters::CParameter::HashLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::HashLog(log),
                    log,
                )?;
                self.hash_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::ChainLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::ChainLog(log),
                    log,
                )?;
                self.chain_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::SearchLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::SearchLog(log),
                    log,
                )?;
                self.search_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::MinMatch(min_match) => {
                let v = u8::try_from(min_match)
                    .ok()
                    .and_then(crate::compress::params::MinMatch::from_u8);
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::MinMatch(min_match),
                    min_match,
                )?;
                self.min_match = v;
            }
            crate::parameters::CParameter::TargetLength(len) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::TargetLength(len),
                    len,
                )?;
                self.target_length = if len == 0 { None } else { Some(len) };
            }
            crate::parameters::CParameter::LdmHashLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::LdmHashLog(log),
                    log,
                )?;
                self.ldm_hash_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::LdmMinMatch(mm) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::LdmMinMatch(mm),
                    mm,
                )?;
                self.ldm_min_match = if mm == 0 { None } else { Some(mm) };
            }
            crate::parameters::CParameter::LdmBucketSizeLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::LdmBucketSizeLog(log),
                    log,
                )?;
                self.ldm_bucket_size_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::LdmHashRateLog(log) => {
                crate::parameters::validate_cparam_bounds(
                    crate::parameters::CParameter::LdmHashRateLog(log),
                    log,
                )?;
                self.ldm_hash_rate_log = u8::try_from(log).ok().and_then(NonZeroU8::new);
            }
            crate::parameters::CParameter::JobSize(_)
            | crate::parameters::CParameter::OverlapSizeLog(_) => {
                self.set_mt_params(parameter);
            }
        }
        Ok(())
    }

    fn set_mt_params(&mut self, parameter: crate::parameters::CParameter) {
        match parameter {
            crate::parameters::CParameter::JobSize(size) => {
                self.job_size = (size != 0).then_some(size as usize);
            }
            crate::parameters::CParameter::OverlapSizeLog(log) => {
                self.overlap_log = (log != 0).then(|| i32::try_from(log).unwrap_or(i32::MAX));
            }
            _ => {}
        }
    }

    crate::stream::encoder_toggle_methods!();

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

    /// Enables multithreaded compression. This is the single public MT-toggle
    /// (`None` disables MT; `Some(0)` uses available parallelism; `Some(N)`
    /// uses N workers).
    ///
    /// `n_workers == 1` dispatches MT-sliced jobs with the sequential executor
    /// (byte-exact with the `-T1` fixtures); `n_workers == 0` uses
    /// `available_parallelism()`, `n_workers > 1` uses `n_workers`. Worker
    /// dispatch uses the `rayon` feature's `RayonExecutor` when available,
    /// otherwise the sequential executor (same MT-slicing either way). The MT
    /// path ignores the checksum flag (cross-job checksum is not yet
    /// implemented) and is used for the plain `compress` / `compress_to_buffer`
    /// paths only; prefix variants keep the plain path.
    pub fn multithread(&mut self, n_workers: Option<u32>) {
        self.nb_workers = match n_workers {
            None => None,
            Some(0) => Some(resolve_worker_count()),
            Some(n) => NonZeroU32::new(n),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::header::parse::parse_header;
    use crate::test_util::repeating_text_data;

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
        assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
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
        assert!(c.window_log(Some(NonZeroU8::new(9).unwrap())).is_err());
        assert!(c.window_log(Some(NonZeroU8::new(32).unwrap())).is_err());
        assert!(c.window_log(Some(NonZeroU8::new(10).unwrap())).is_ok());
        assert!(c.window_log(Some(NonZeroU8::new(31).unwrap())).is_ok());
    }

    #[test]
    fn window_log_feeds_compress() {
        let mut c = Compressor::new(3).unwrap();
        c.window_log(Some(NonZeroU8::new(14).unwrap())).unwrap();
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
    fn set_parameter_job_size_and_overlap_log_ok() {
        let mut c = Compressor::new(3).unwrap();
        // JobSize/OverlapSizeLog are MT-only but silently accepted.
        assert!(
            c.set_parameter(crate::parameters::CParameter::JobSize(0))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::JobSize(1))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::JobSize(1_000_000_000))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(0))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(1))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(9))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(100))
                .is_ok()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
                true
            ))
            .is_ok()
        );
    }

    #[test]
    fn job_size_and_overlap_log_ignored_in_single_thread_path() {
        let data = repeating_text_data(300 * 1024);
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::JobSize(1024 * 1024))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(4))
            .unwrap();
        let frame = c.compress(&data).unwrap();
        let mut c_default = Compressor::new(3).unwrap();
        let default_frame = c_default.compress(&data).unwrap();
        assert_eq!(frame, default_frame);
    }

    #[test]
    fn set_pledged_src_size_mismatch_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_pledged_src_size(Some(42));
        let frame = c.compress(b"hello world");
        assert!(frame.is_err());
        c.set_pledged_src_size(Some(11));
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.content_size, Some(11));
        c.set_pledged_src_size(None);
        let _ = c.compress(b"hello world").unwrap();
    }

    #[test]
    fn include_checksum_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_checksum(true);
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.checksum);
    }

    #[test]
    fn include_contentsize_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_contentsize(false);
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.content_size.is_none());
    }

    #[test]
    fn include_magicbytes_applied() {
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(b"hello world").unwrap();
        let (header, _) = parse_header(&frame[..]).unwrap();
        assert_eq!(header.content_size, Some(11));
        let mut c2 = Compressor::new(3).unwrap();
        c2.include_magicbytes(true);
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
        c.include_dictid(false);
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
        c.include_dictid(true);
        let frame2 = c.compress(b"hello world").unwrap();
        let r2 = &frame2[4..];
        let (header2, _) = parse_header(r2).unwrap();
        assert_eq!(header2.dict_id, NonZeroU32::new(0x1234_5678));
    }

    #[test]
    fn long_distance_matching_ok_and_roundtrips() {
        // Level 15 uses BtUltra2 strategy with a default window log of 22
        // (LDM off by default); forcing LDM on must still emit a valid frame.
        let mut c = Compressor::new(15).unwrap();
        c.long_distance_matching(true);
        let mut data = Vec::new();
        for i in 0..4096usize / 64 {
            data.extend_from_slice(
                format!("line {i:06}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
            );
        }
        data.truncate(4096);
        let frame = c.compress(&data).unwrap();
        assert!(frame.len() > 4);
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
        let mut c2 = Compressor::new(15).unwrap();
        c2.long_distance_matching(false);
        let frame2 = c2.compress(&data).unwrap();
        assert!(frame2.len() > 4);
        let out = crate::test_util::decompress_golden(&frame2, None);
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
    fn set_target_cblock_size_roundtrip_single_block() {
        // Target cblock size budgets sub-blocks inside an outer block, not the
        // outer block layout: 150_000 bytes at level 3 still emits the plain
        // outer blocks (target only drives in-block sub-block slicing).
        let mut c = Compressor::new(3).unwrap();
        c.set_target_cblock_size(NonZeroU32::new(1024));
        let mut data = Vec::new();
        for i in 0..150_000u32 {
            data.push(u8::try_from(i % 251).unwrap());
        }
        let frame = c.compress(&data).unwrap();
        let r = &frame[4..];
        let (header, mut rest) = parse_header(r).unwrap();
        assert!(header.single_segment);
        loop {
            let (block, next) =
                crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
            let body = match block.kind {
                crate::decompress::block::BlockKind::Rle => 1,
                _ => block.size as usize,
            };
            rest = &next[body..];
            if block.last_block {
                break;
            }
        }
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn set_target_cblock_size_none_unchanged() {
        let mut c = Compressor::new(3).unwrap();
        c.set_target_cblock_size(None);
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = c.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_target_cblock_size_ok() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::TargetCBlockSize(1024))
            .unwrap();
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = c.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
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
        let out = crate::test_util::decompress_golden(&frame, None);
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
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn second_compress_on_same_compressor_advances_row_hash_salt() {
        use crate::compress::strategy::greedy_row::{FIRST_HASH_SALT, advance_hash_salt};
        let mut data = Vec::new();
        while data.len() < 65536 {
            data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
        }
        data.truncate(65536);
        let mut c = Compressor::new(5).unwrap();
        let first = c.compress(&data).unwrap();
        assert_eq!(c.workspace.row_hash_salt, FIRST_HASH_SALT);
        assert_ne!(c.workspace.row_hash_salt_entropy, 0);
        let entropy_after_first = c.workspace.row_hash_salt_entropy;
        let second = c.compress(&data).unwrap();
        assert_eq!(crate::test_util::decompress_golden(&first, None), data);
        assert_eq!(crate::test_util::decompress_golden(&second, None), data);
        assert_eq!(
            c.workspace.row_hash_salt,
            advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
        );
        assert_ne!(c.workspace.row_hash_salt_entropy, entropy_after_first);
    }

    #[test]
    fn second_mt_compress_on_same_compressor_advances_pool_hash_salt() {
        use crate::compress::strategy::greedy_row::{FIRST_HASH_SALT, advance_hash_salt};
        let mut data = Vec::new();
        while data.len() < 600_000 {
            data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
        }
        data.truncate(600_000);
        let mut c = Compressor::new(5).unwrap();
        c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::Greedy,
        ))
        .unwrap();
        c.multithread(Some(1));
        let first = c.compress(&data).unwrap();
        let pool_after_first = c.mt_salt_pool.states();
        assert_ne!(pool_after_first, []);
        for (salt, entropy) in &pool_after_first {
            assert_eq!(*salt, FIRST_HASH_SALT);
            assert_ne!(*entropy, 0);
        }
        let second = c.compress(&data).unwrap();
        assert_eq!(crate::test_util::decompress_golden(&first, None), data);
        assert_eq!(crate::test_util::decompress_golden(&second, None), data);
        let pool_after_second = c.mt_salt_pool.states();
        assert_eq!(pool_after_second.len(), pool_after_first.len());
        for ((salt, entropy), (first_salt, first_entropy)) in
            pool_after_second.iter().zip(&pool_after_first)
        {
            assert_eq!(*first_salt, FIRST_HASH_SALT);
            assert_eq!(*salt, advance_hash_salt(FIRST_HASH_SALT, *first_entropy));
            assert_ne!(*entropy, *first_entropy);
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn second_mt_compress_parallel_advances_pool_hash_salt() {
        use crate::compress::strategy::greedy_row::{FIRST_HASH_SALT, advance_hash_salt};
        let mut data = Vec::new();
        while data.len() < 600_000 {
            data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
        }
        data.truncate(600_000);
        let mut c = Compressor::new(5).unwrap();
        c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::Greedy,
        ))
        .unwrap();
        c.multithread(Some(2));
        let first = c.compress(&data).unwrap();
        let pool_after_first = c.mt_salt_pool.states();
        assert_ne!(pool_after_first, []);
        for (salt, entropy) in &pool_after_first {
            assert_eq!(*salt, FIRST_HASH_SALT);
            assert_ne!(*entropy, 0);
        }
        let second = c.compress(&data).unwrap();
        assert_eq!(crate::test_util::decompress_golden(&first, None), data);
        assert_eq!(crate::test_util::decompress_golden(&second, None), data);
        let pool_after_second = c.mt_salt_pool.states();
        assert_eq!(pool_after_second.len(), pool_after_first.len());
        for ((salt, entropy), (first_salt, first_entropy)) in
            pool_after_second.iter().zip(&pool_after_first)
        {
            assert_eq!(*first_salt, FIRST_HASH_SALT);
            assert_eq!(*salt, advance_hash_salt(FIRST_HASH_SALT, *first_entropy));
            assert_ne!(*entropy, *first_entropy);
        }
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
            let out = crate::test_util::decompress_golden(&frame, None);
            assert_eq!(out, data);
        }
    }

    #[test]
    fn multithread_sets_workers_and_encodes() {
        let data = b"multithread routing smoke data".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.multithread(Some(1));
        let frame = c.compress(&data).unwrap();
        let (header, _) = parse_header(&frame[4..]).unwrap();
        assert_eq!(header.content_size, Some(data.len() as u64));
    }

    #[test]
    fn multithread_tier3_roundtrips() {
        let data = b"tier3 roundtrip fixture segment".repeat(3000);
        let mut m = Compressor::new(3).unwrap();
        m.multithread(Some(0));
        let frame = m.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn multithread_tier1_roundtrips() {
        let data = b"hello world, this is a multithread roundtrip fixture data".repeat(200);
        let mut m = Compressor::new(3).unwrap();
        m.multithread(Some(1));
        let frame = m.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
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
        assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
    }

    #[test]
    fn set_parameter_hash_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::HashLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::HashLog(6))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::HashLog(30))
            .unwrap();
        let err = c
            .set_parameter(crate::parameters::CParameter::HashLog(5))
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: param out of bounds");
        assert!(
            c.set_parameter(crate::parameters::CParameter::HashLog(31))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_ldm_hash_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashLog(6))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashLog(30))
            .unwrap();
        let err = c
            .set_parameter(crate::parameters::CParameter::LdmHashLog(5))
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: param out of bounds");
        assert!(
            c.set_parameter(crate::parameters::CParameter::LdmHashLog(31))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_ldm_min_match_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4096))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::LdmMinMatch(3))
                .is_err()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4097))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_ldm_bucket_size_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(1))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(8))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(9))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_ldm_hash_rate_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(25))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(100))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_ldm_compress_deterministic() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 97) as u8).collect();
        let mut frames = Vec::new();
        for _ in 0..2 {
            let mut c = Compressor::new(3).unwrap();
            c.set_parameter(crate::parameters::CParameter::Strategy(
                crate::parameters::Strategy::BtUltra,
            ))
            .unwrap();
            c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
                true,
            ))
            .unwrap();
            c.set_parameter(crate::parameters::CParameter::LdmHashLog(0))
                .unwrap();
            c.set_parameter(crate::parameters::CParameter::LdmMinMatch(32))
                .unwrap();
            c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(4))
                .unwrap();
            c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(8))
                .unwrap();
            frames.push(c.compress(&data).unwrap());
        }
        assert_eq!(frames[0], frames[1]);
        let decoded = crate::bulk::decompress(&frames[0], data.len()).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn set_parameter_chain_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::ChainLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::ChainLog(6))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::ChainLog(30))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::ChainLog(5))
                .is_err()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::ChainLog(31))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_search_log_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::SearchLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::SearchLog(1))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::SearchLog(30))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::SearchLog(31))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_min_match_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::MinMatch(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::MinMatch(3))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::MinMatch(7))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::MinMatch(2))
                .is_err()
        );
        assert!(
            c.set_parameter(crate::parameters::CParameter::MinMatch(8))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_target_length_bounds_ok_and_errors() {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::TargetLength(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::TargetLength(131_072))
            .unwrap();
        assert!(
            c.set_parameter(crate::parameters::CParameter::TargetLength(131_073))
                .is_err()
        );
    }

    #[test]
    fn set_parameter_cparams_roundtrips() {
        let data: Vec<u8> = (0..4096usize)
            .map(|i| u8::try_from(i % 43).unwrap())
            .collect();
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::HashLog(20))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::ChainLog(18))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::SearchLog(5))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::MinMatch(5))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::TargetLength(16))
            .unwrap();
        let frame = c.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }
}

#[cfg(test)]
mod zero_alloc_tests {
    use super::*;
    use crate::bulk::Decompressor;
    use crate::test_util::repeating_text_data;

    #[test]
    fn compress_into_vec_roundtrips_single_and_multi_block() {
        let data_64k = repeating_text_data(64 * 1024);
        let data_300k = repeating_text_data(300 * 1024);
        let mut c = Compressor::new(3).unwrap();
        let mut dst = Vec::new();
        let n = c.compress_into_vec(&data_64k, &mut dst).unwrap();
        assert!(n > 0);
        assert_eq!(dst.len(), n);
        let mut d = Decompressor::default();
        let mut out = Vec::new();
        d.decompress_into_vec(&dst, &mut out).unwrap();
        assert_eq!(out, data_64k);

        let n = c.compress_into_vec(&data_300k, &mut dst).unwrap();
        assert!(n > 0);
        let mut out2 = Vec::new();
        d.decompress_into_vec(&dst, &mut out2).unwrap();
        assert_eq!(out2, data_300k);
    }

    #[test]
    fn compress_into_vec_retains_dst_capacity_across_calls() {
        let data = repeating_text_data(64 * 1024);
        let mut c = Compressor::new(3).unwrap();
        let mut dst = Vec::new();
        c.compress_into_vec(&data, &mut dst).unwrap();
        let cap = dst.capacity();
        assert!(cap > 0);
        c.compress_into_vec(&data, &mut dst).unwrap();
        assert!(dst.capacity() >= cap);
    }

    #[test]
    fn compress_to_slice_exact_fit_and_undersized() {
        let data = repeating_text_data(64 * 1024);
        let mut c = Compressor::new(3).unwrap();
        // First exact-fit call to learn the required size.
        let mut scratch = Vec::new();
        c.compress_into_vec(&data, &mut scratch).unwrap();
        let n = scratch.len();

        let mut dst = vec![0u8; n];
        let written = c.compress_to_slice(&data, &mut dst).unwrap();
        assert_eq!(written, n);
        assert_eq!(dst, scratch);

        let mut small = vec![0u8; n - 1];
        let err = c.compress_to_slice(&data, &mut small).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");

        let mut tiny = [0u8; 1];
        let err = c.compress_to_slice(&data, &mut tiny).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");
    }

    #[test]
    fn compress_to_slice_with_checksum() {
        let data = repeating_text_data(1024);
        let mut c = Compressor::new(3).unwrap();
        c.include_checksum(true);
        let mut scratch = Vec::new();
        c.compress_into_vec(&data, &mut scratch).unwrap();
        let mut dst = vec![0u8; scratch.len()];
        let written = c.compress_to_slice(&data, &mut dst).unwrap();
        assert_eq!(written, scratch.len());
        assert_eq!(dst, scratch);
    }

    #[test]
    fn compress_into_vec_same_buffer_reused_across_data_sizes() {
        let mut c = Compressor::new(3).unwrap();
        let mut dst = Vec::new();
        let small = b"tiny".to_vec();
        let big = repeating_text_data(300 * 1024);
        c.compress_into_vec(&small, &mut dst).unwrap();
        let small_n = dst.len();
        c.compress_into_vec(&big, &mut dst).unwrap();
        assert!(dst.len() > small_n);
        let mut out = Vec::new();
        Decompressor::default()
            .decompress_into_vec(&dst, &mut out)
            .unwrap();
        assert_eq!(out, big);
    }
}

impl crate::compress::mt::MTEncoderState for Compressor<'_> {
    fn toggles(&self) -> FrameToggles {
        self.toggles
    }
    fn window_log(&self) -> Option<NonZeroU8> {
        self.window_log
    }
    fn level(&self) -> i32 {
        self.level
    }
    fn target_cblock_size(&self) -> Option<NonZeroU32> {
        self.target_cblock_size
    }
    fn strategy(&self) -> Option<crate::parameters::Strategy> {
        self.strategy
    }
    fn pledged_src_size(&self) -> Option<u64> {
        self.pledged_src_size
    }
    fn dictionary(&self) -> Option<&DictState<'_>> {
        self.dictionary.as_ref()
    }
    fn enable_ldm(&self) -> Option<bool> {
        self.enable_ldm
    }
    fn hash_log(&self) -> Option<NonZeroU8> {
        self.hash_log
    }
    fn chain_log(&self) -> Option<NonZeroU8> {
        self.chain_log
    }
    fn search_log(&self) -> Option<NonZeroU8> {
        self.search_log
    }
    fn min_match(&self) -> Option<crate::compress::params::MinMatch> {
        self.min_match
    }
    fn target_length(&self) -> Option<u32> {
        self.target_length
    }
    fn ldm_hash_log(&self) -> Option<NonZeroU8> {
        self.ldm_hash_log
    }
    fn ldm_bucket_size_log(&self) -> Option<NonZeroU8> {
        self.ldm_bucket_size_log
    }
    fn ldm_min_match(&self) -> Option<u32> {
        self.ldm_min_match
    }
    fn ldm_hash_rate_log(&self) -> Option<NonZeroU8> {
        self.ldm_hash_rate_log
    }
    fn job_size(&self) -> Option<usize> {
        self.job_size
    }
    fn overlap_log(&self) -> Option<i32> {
        self.overlap_log
    }
}
