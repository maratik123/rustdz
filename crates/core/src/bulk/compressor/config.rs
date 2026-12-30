use crate::compress::mt::{MtSaltPool, WorkerCountMode, resolve_worker_count};
use crate::compress::params::{WINDOWLOG_MAX, WINDOWLOG_MIN};
use crate::dict::{DictState, EncoderDictionary, validate};
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters::validate_level;
use crate::workspace::CompressWorkspace;
use std::borrow::Cow;
use std::fmt;
use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;

/// A bulk compressor.
pub struct Compressor<'a> {
    pub(crate) level: i32,
    pub(crate) window_log: Option<NonZeroU8>,
    pub(crate) dictionary: Option<DictState<'a>>,
    pub(crate) toggles: FrameToggles,
    pub(crate) enable_ldm: Option<bool>,
    pub(crate) target_cblock_size: Option<NonZeroU32>,
    pub(crate) strategy: Option<crate::parameters::Strategy>,
    pub(crate) hash_log: Option<NonZeroU8>,
    pub(crate) chain_log: Option<NonZeroU8>,
    pub(crate) search_log: Option<NonZeroU8>,
    pub(crate) min_match: Option<crate::compress::params::MinMatch>,
    pub(crate) target_length: Option<u32>,
    pub(crate) ldm_hash_log: Option<NonZeroU8>,
    pub(crate) ldm_bucket_size_log: Option<NonZeroU8>,
    pub(crate) ldm_min_match: Option<u32>,
    pub(crate) ldm_hash_rate_log: Option<NonZeroU8>,
    pub(crate) job_size: Option<usize>,
    pub(crate) overlap_log: Option<i32>,
    pub(crate) stable_in_buffer: bool,
    pub(crate) stable_out_buffer: bool,
    pub(crate) src_size_hint: u32,
    pub(crate) max_block_size: u32,
    pub(crate) pledged_src_size: Option<u64>,
    pub(crate) nb_workers: Option<NonZeroU32>,
    pub(crate) workspace: CompressWorkspace,
    /// Persistent MT salt pool: each MT job's `CCtx` salt/entropy, advanced
    /// on each `mt_compress` call like the C `mtctx` `CCtx` pool.
    pub(crate) mt_salt_pool: Arc<MtSaltPool>,
    pub(crate) blocks: Vec<u8>,
    pub(crate) out: Vec<u8>,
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
            stable_in_buffer: false,
            stable_out_buffer: false,
            src_size_hint: 0,
            max_block_size: 0,
            pledged_src_size: None,
            nb_workers: None,
            workspace: CompressWorkspace::new(),
            mt_salt_pool: Arc::new(MtSaltPool::new()),
            blocks: Vec::new(),
            out: Vec::new(),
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
            ..Self::default()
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

    const fn params_view(&mut self) -> crate::stream::EncoderParams<'_> {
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
        } = &mut *self;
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
        crate::stream::apply_cparam(&mut self.params_view(), parameter)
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
        self.multithread_with_mode(n_workers, WorkerCountMode::Logical);
    }

    /// Enables multithreaded compression with an explicit `-T0` counting mode
    /// ([`WorkerCountMode::Physical`] is the CLI `--auto-threads` default).
    /// `Some(0)` resolves via `resolve_worker_count(mode)`; other values
    /// are used verbatim.
    pub fn multithread_with_mode(&mut self, n_workers: Option<u32>, mode: WorkerCountMode) {
        self.nb_workers = match n_workers {
            None => None,
            Some(0) => Some(resolve_worker_count(mode)),
            Some(n) => NonZeroU32::new(n),
        };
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
    fn max_block_size(&self) -> u32 {
        self.max_block_size
    }
}
