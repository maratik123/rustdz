#[cfg(not(feature = "parallel"))]
use crate::cancel::NeverCancelled;
#[cfg(feature = "parallel")]
use crate::compress::mt::MtSaltPool;
#[cfg(not(feature = "parallel"))]
use crate::compress::{FrameCoreInput, dict_content_size, encode_frame_into_out};
use crate::dict::DictState;
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
#[cfg(feature = "parallel")]
use crate::parallel::BlockExecutor;
use crate::stream::FrameSettingsSource;
#[cfg(feature = "parallel")]
use crate::stream::sync_parallel::ParallelState;
#[cfg(not(feature = "parallel"))]
use crate::stream::{check_pledged_size, make_frame_settings};
use crate::workspace::CompressWorkspace;
use std::io::{self, Write};
use std::num::NonZeroU8;
use std::num::NonZeroU32;
#[cfg(feature = "parallel")]
use std::sync::Arc;

/// Mode-specific state for `Encoder`: the single-thread buffers/workspace,
/// or the parallel ring-buffer state. Only one variant exists per build —
/// `Single` without `parallel`, `Parallel` with it — so construction picks
/// the variant and every other operation dispatches on it.
pub(super) enum Mode {
    #[cfg(not(feature = "parallel"))]
    Single {
        buffer: Vec<u8>,
        workspace: CompressWorkspace,
        blocks: Vec<u8>,
        pending: Vec<u8>,
        pending_offset: usize,
    },
    #[cfg(feature = "parallel")]
    Parallel {
        state: Option<ParallelState>,
        custom_executor: Option<Arc<dyn BlockExecutor>>,
        /// Persistent MT salt pool, like `Compressor::mt_salt_pool`: each MT
        /// job's `(hashSalt, hashSaltEntropy)` advances across `flush`/`finish`
        /// frames on this encoder instead of restarting from a zeroed `CCtx`.
        mt_salt_pool: Arc<MtSaltPool>,
        /// Persistent single-thread workspace for the `<= JOBSIZE_MIN`
        /// delegation, like `Compressor::workspace`: its row hash-salt state
        /// advances across frames on this encoder.
        mt_workspace: CompressWorkspace,
    },
}

/// A writer-side encoder.
pub struct Encoder<'a, W> {
    pub(super) writer: W,
    pub(super) level: i32,
    pub(super) dictionary: Option<DictState<'a>>,
    pub(super) toggles: FrameToggles,
    pub(super) window_log: Option<NonZeroU8>,
    pub(super) pledged_src_size: Option<u64>,
    pub(super) enable_ldm: Option<bool>,
    pub(super) target_cblock_size: Option<NonZeroU32>,
    pub(super) strategy: Option<crate::parameters::Strategy>,
    pub(super) hash_log: Option<NonZeroU8>,
    pub(super) chain_log: Option<NonZeroU8>,
    pub(super) search_log: Option<NonZeroU8>,
    pub(super) min_match: Option<crate::compress::params::MinMatch>,
    pub(super) target_length: Option<u32>,
    pub(super) ldm_hash_log: Option<NonZeroU8>,
    pub(super) ldm_bucket_size_log: Option<NonZeroU8>,
    pub(super) ldm_min_match: Option<u32>,
    pub(super) ldm_hash_rate_log: Option<NonZeroU8>,
    pub(super) job_size: Option<usize>,
    pub(super) overlap_log: Option<i32>,
    pub(super) stable_in_buffer: bool,
    pub(super) stable_out_buffer: bool,
    pub(super) src_size_hint: u32,
    pub(super) max_block_size: u32,
    pub(super) finished: bool,
    pub(super) mode: Mode,
    pub(super) nb_workers: Option<NonZeroU32>,
}

/// Shared constructor state for `Encoder`: all fields that do not require
/// runtime allocation, with the given `level` and `dictionary`.
pub(super) fn encoder_base<W: Write>(
    writer: W,
    level: i32,
    dictionary: Option<DictState<'_>>,
) -> Encoder<'_, W> {
    Encoder {
        writer,
        level,
        dictionary,
        toggles: FrameToggles::default(),
        window_log: None,
        pledged_src_size: None,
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
        finished: false,
        #[cfg(not(feature = "parallel"))]
        mode: Mode::Single {
            buffer: Vec::new(),
            workspace: CompressWorkspace::new(),
            blocks: Vec::new(),
            pending: Vec::new(),
            pending_offset: 0,
        },
        #[cfg(feature = "parallel")]
        mode: Mode::Parallel {
            state: None,
            custom_executor: None,
            mt_salt_pool: Arc::new(MtSaltPool::new()),
            mt_workspace: CompressWorkspace::new(),
        },
        nb_workers: None,
    }
}

/// Reserved output buffer size (same as zstd-rs's `try_writer`).
#[cfg(not(feature = "parallel"))]
const RESERVED_BUFFER_SIZE: usize = 32 * 1024;

#[cfg(not(feature = "parallel"))]
pub(super) fn reserved_buffer() -> Result<Vec<u8>, Error> {
    let mut buffer: Vec<u8> = Vec::new();
    buffer
        .try_reserve_exact(RESERVED_BUFFER_SIZE)
        .map_err(Error::OutOfMemory)?;
    Ok(buffer)
}

impl<W: Write> Encoder<'_, W> {
    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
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
    /// `available_parallelism()` and `n_workers > 1` uses `n_workers`, dispatching
    /// through the executor from `with_executor()` (when set), else the
    /// `rayon` executor under `rayon`, else the sequential executor. Input is
    /// buffered and encoded as one MT single-frame emission per `flush`/`finish`
    /// (not chunked at 128 KiB). Inputs at or below the job floor produce the
    /// plain single-thread frame. The MT path ignores the checksum flag and the
    /// strategy override (cross-job checksum and windowed strategy are not yet
    /// implemented).
    ///
    pub fn multithread(&mut self, n_workers: Option<u32>) {
        self.multithread_with_mode(n_workers, crate::compress::WorkerCountMode::Logical);
    }

    /// Enables multithreaded compression with an explicit `-T0` counting mode
    /// ([`crate::compress::WorkerCountMode::Physical`] is the CLI
    /// `--auto-threads` default). `Some(0)` resolves via
    /// `resolve_worker_count(mode)`; other values are used verbatim.
    pub fn multithread_with_mode(
        &mut self,
        n_workers: Option<u32>,
        mode: crate::compress::WorkerCountMode,
    ) {
        self.nb_workers = match n_workers {
            None => None,
            Some(0) => Some(crate::compress::mt::resolve_worker_count(mode)),
            Some(n) => NonZeroU32::new(n),
        };
    }

    /// Sets the maximum back-reference distance.
    ///
    /// The window size is capped at `1 << log_distance`; `0` selects the level's
    /// default.
    pub const fn window_log(&mut self, log_distance: Option<NonZeroU8>) {
        self.window_log = log_distance;
    }

    #[cfg(not(feature = "parallel"))]
    fn encode_final_chunk(&mut self, data: &[u8]) -> Result<(), Error> {
        if let Some(n_workers) = self.nb_workers {
            let opts = crate::compress::mt::mt_opts_from_encoder(self)?;
            let result =
                crate::compress::mt::mt_encode(data, &opts, n_workers.get(), NeverCancelled);
            match &mut self.mode {
                Mode::Single { pending, .. } => *pending = result?,
            }
            Ok(())
        } else {
            let settings = make_frame_settings(self.frame_settings_input(data.len()));
            match &mut self.mode {
                Mode::Single {
                    pending,
                    workspace,
                    blocks,
                    ..
                } => encode_frame_into_out(
                    FrameCoreInput {
                        data,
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
                    &mut *workspace,
                    &mut *blocks,
                    &mut *pending,
                ),
            }
        }
    }

    #[cfg(not(feature = "parallel"))]
    fn write_single(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.mode {
            Mode::Single {
                buffer, pending, ..
            } => {
                if !pending.is_empty() {
                    return Err(io::Error::other("encoder is finished"));
                }
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
        }
    }

    #[cfg(not(feature = "parallel"))]
    pub(super) fn flush_serial(&mut self) -> io::Result<()> {
        let pending_empty = match &self.mode {
            Mode::Single { pending, .. } => pending.is_empty(),
        };
        if pending_empty {
            let data = match &mut self.mode {
                Mode::Single { buffer, .. } => std::mem::take(buffer),
            };
            check_pledged_size(self.pledged_src_size, data.len()).map_err(io::Error::from)?;
            if let Err(e) = self.encode_final_chunk(&data) {
                match &mut self.mode {
                    Mode::Single {
                        pending, buffer, ..
                    } => {
                        pending.clear();
                        *buffer = data;
                    }
                }
                return Err(io::Error::from(e));
            }
            match &mut self.mode {
                Mode::Single { pending_offset, .. } => *pending_offset = 0,
            }
        }
        match &mut self.mode {
            Mode::Single {
                pending,
                pending_offset,
                ..
            } => {
                crate::stream::write_frame(&mut self.writer, pending, pending_offset)?;
                pending.clear();
                *pending_offset = 0;
            }
        }
        Ok(())
    }
}

impl<'a, W: Write> FrameSettingsSource<'a> for Encoder<'a, W> {
    fn toggles(&self) -> FrameToggles {
        self.toggles
    }
    fn pledged(&self) -> Option<u64> {
        self.pledged_src_size
    }
    fn dictionary(&self) -> Option<DictState<'a>> {
        self.dictionary.clone()
    }
    fn enable_ldm(&self) -> Option<bool> {
        self.enable_ldm
    }
    fn target_cblock_size(&self) -> Option<NonZeroU32> {
        self.target_cblock_size
    }
    fn strategy(&self) -> Option<crate::parameters::Strategy> {
        self.strategy
    }
    fn overrides(&self) -> crate::compress::params::ParamOverrides {
        crate::compress::params::ParamOverrides {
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
    fn max_block_size(&self) -> u32 {
        self.max_block_size
    }
}

impl<W: Write> crate::stream::EncoderParamsView for Encoder<'_, W> {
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
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        match &self.mode {
            #[cfg(not(feature = "parallel"))]
            Mode::Single { .. } => self.write_single(buf),
            #[cfg(feature = "parallel")]
            Mode::Parallel { .. } => self.write_parallel(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        match &self.mode {
            #[cfg(not(feature = "parallel"))]
            Mode::Single { .. } => self.flush_serial(),
            #[cfg(feature = "parallel")]
            Mode::Parallel { .. } => self.flush_parallel(),
        }
    }
}

impl<W: Write> crate::compress::mt::MTEncoderState for Encoder<'_, W> {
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
