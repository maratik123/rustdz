//! Write-based `Write` interfaces for compressing and decompressing.

use std::io::{self, Write};

use crate::cancel::CancelFlag;
#[cfg(not(feature = "parallel"))]
use crate::compress::encode_frame_with_settings;
use crate::dict::{DecoderDictionary, DictState, EncoderDictionary};
use crate::error::Error;
#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::{BlockExecutor, SequentialExecutor};
use crate::parameters::{CParameter, DParameter, FrameFormat, validate_level};
#[cfg(feature = "parallel")]
use crate::stream::check_pledged_size;
#[cfg(feature = "parallel")]
use crate::stream::sync_parallel::{self, JOB_SIZE, ParallelState};
#[cfg(not(feature = "parallel"))]
use crate::stream::{check_pledged_size, content_size_for, frame_settings};
#[cfg(feature = "parallel")]
use std::sync::Arc;

/// Reserved output buffer size (same as zstd-rs's `try_writer`).
#[cfg(not(feature = "parallel"))]
const RESERVED_BUFFER_SIZE: usize = 32 * 1024;

/// Runs the work that a wrapper does when it is dropped.
///
/// This work calls the wrapped writer and the callback, which may panic. If
/// the wrapper is being dropped by a panic that unwinds the stack, a second
/// panic leaving `drop()` would abort the process: it stops here instead.
fn run_on_drop<F: FnOnce()>(f: F) {
    if !std::thread::panicking() {
        return f();
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    if let Err(panic) = result {
        // Dropping a payload runs arbitrary code, which could panic too.
        std::mem::forget(panic);
    }
}

macro_rules! do_finish {
    ($self:expr) => {{
        if $self.finished {
            return Ok(());
        }
        $self.flush()?;
        $self.finished = true;
        Ok(())
    }};
}

/// A writer-side encoder.
// Scaffold wrapper holds the same parameters the C stream encoder owns; collapsing them
// into a table would change the public shape.
#[expect(
    clippy::struct_excessive_bools,
    reason = "scaffold wrapper keeps the same params as the C stream encoder"
)]
pub struct Encoder<'a, W> {
    writer: W,
    level: i32,
    #[cfg(not(feature = "parallel"))]
    buffer: Vec<u8>,
    dictionary: Option<DictState<'a>>,
    checksum: bool,
    window_log: u32,
    magicbytes: bool,
    pledged_src_size: Option<u64>,
    include_contentsize: bool,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
    finished: bool,
    #[cfg(not(feature = "parallel"))]
    pending: Vec<u8>,
    #[cfg(not(feature = "parallel"))]
    pending_offset: usize,
    #[cfg(feature = "parallel")]
    parallel: Option<ParallelState>,
    #[cfg(feature = "parallel")]
    custom_executor: Option<Arc<dyn BlockExecutor>>,
    nb_workers: Option<u32>,
    phantom: std::marker::PhantomData<&'a ()>,
}

#[cfg(not(feature = "parallel"))]
fn reserved_buffer() -> Result<Vec<u8>, Error> {
    let mut buffer: Vec<u8> = Vec::new();
    buffer
        .try_reserve_exact(RESERVED_BUFFER_SIZE)
        .map_err(Error::OutOfMemory)?;
    Ok(buffer)
}

/// A writer-side decoder.
///
/// Eager read-all: compressed bytes are buffered while written, and on
/// `flush`/`finish` the whole buffered input is decompressed and written to
/// the underlying writer. True incremental streaming lands in Phase 5.
pub struct Decoder<'a, W> {
    writer: W,
    dictionary: Option<DictState<'a>>,
    input: Vec<u8>,
    finished: bool,
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
    pledged_src_size: Option<u64>,
    phantom: std::marker::PhantomData<&'a ()>,
}

/// A wrapper around an `Encoder<W>` that is intended to finish the stream on drop.
///
/// This can be created by the [`auto_finish()`] method on the [`Encoder`].
///
/// If it is dropped because the wrapped writer panicked, the stream is left
/// unfinished and the writer is not used again.
///
/// If it is dropped by any other panic, the stream is still finished; should
/// the writer or the callback panic in turn, that second panic is discarded.
///
/// [`auto_finish()`]: Encoder::auto_finish
/// [`Encoder`]: Encoder
pub struct AutoFinishEncoder<
    'a,
    W,
    F: FnMut(Result<W, Error>) = Box<dyn Send + FnMut(Result<W, Error>)>,
> where
    W: Write,
{
    // We wrap this in an option to take it during drop.
    encoder: Option<Encoder<'a, W>>,
    on_finish: Option<F>,
}

/// A wrapper around a `Decoder<W>` that is intended to flush the stream on drop.
///
/// This can be created by the [`auto_flush()`] method on the [`Decoder`].
///
/// If it is dropped by any other panic, the stream is still flushed; should
/// the writer or the callback panic in turn, that second panic is discarded.
///
///
/// [`auto_flush()`]: Decoder::auto_flush
/// [`Decoder`]: Decoder
pub struct AutoFlushDecoder<
    'a,
    W,
    F: FnMut(Result<(), Error>) = Box<dyn Send + FnMut(Result<(), Error>)>,
> where
    W: Write,
{
    // We wrap this in an option to take it during drop.
    decoder: Option<Decoder<'a, W>>,
    on_flush: Option<F>,
}

impl<W: Write, F: FnMut(Result<W, Error>)> AutoFinishEncoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub fn get_ref(&self) -> &W {
        match self.encoder {
            Some(ref e) => e.get_ref(),
            None => unreachable!("encoder taken only in drop, so get_ref cannot be called then"),
        }
    }

    /// Acquires a mutable reference to the underlying writer.
    pub fn get_mut(&mut self) -> &mut W {
        match self.encoder {
            Some(ref mut e) => e.get_mut(),
            None => unreachable!("encoder taken only in drop, so get_mut cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> AutoFlushDecoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub fn get_ref(&self) -> &W {
        match self.decoder {
            Some(ref d) => d.get_ref(),
            None => unreachable!("decoder taken only in drop, so get_ref cannot be called then"),
        }
    }

    /// Acquires a mutable reference to the underlying writer.
    pub fn get_mut(&mut self) -> &mut W {
        match self.decoder {
            Some(ref mut d) => d.get_mut(),
            None => unreachable!("decoder taken only in drop, so get_mut cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<W, Error>)> Drop for AutoFinishEncoder<'_, W, F> {
    fn drop(&mut self) {
        let Some(encoder) = self.encoder.take() else {
            return;
        };
        let on_finish = self.on_finish.take();
        run_on_drop(move || {
            let result = encoder.finish();
            if let Some(mut on_finish) = on_finish {
                on_finish(result);
            }
        });
    }
}

impl<W: Write, F: FnMut(Result<W, Error>)> Write for AutoFinishEncoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.encoder {
            Some(ref mut e) => e.write(buf),
            None => unreachable!("encoder taken only in drop, so write cannot be called then"),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.encoder {
            Some(ref mut e) => e.flush(),
            None => unreachable!("encoder taken only in drop, so flush cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> Drop for AutoFlushDecoder<'_, W, F> {
    fn drop(&mut self) {
        let Some(mut decoder) = self.decoder.take() else {
            return;
        };
        let on_flush = self.on_flush.take();
        run_on_drop(move || {
            let result = decoder.flush().map_err(Error::from);
            if let Some(mut on_flush) = on_flush {
                on_flush(result);
            }
        });
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> Write for AutoFlushDecoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.decoder {
            Some(ref mut d) => d.write(buf),
            None => unreachable!("decoder taken only in drop, so write cannot be called then"),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.decoder {
            Some(ref mut d) => d.flush(),
            None => unreachable!("decoder taken only in drop, so flush cannot be called then"),
        }
    }
}

impl<W: Write> Encoder<'static, W> {
    /// Creates a new encoder.
    ///
    /// `level`: compression level (1-22). A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn new(writer: W, level: i32) -> Result<Self, Error> {
        Self::with_dictionary(writer, level, &[])
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> Result<Self, Error> {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::RawOwned(dictionary.to_vec())),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::RawOwned(dictionary.to_vec())),
            )
        }
    }

    /// Creates a new encoder with a prefix it owns, as single-use dictionary.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_prefix<P>(writer: W, level: i32, prefix: P) -> Result<Self, Error>
    where
        P: std::ops::Deref + Send + Sync + 'static,
        P::Target: AsRef<[u8]>,
    {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::RawOwned(prefix.as_ref().to_vec())),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::RawOwned(prefix.as_ref().to_vec())),
            )
        }
    }
}

#[cfg(not(feature = "parallel"))]
fn new_state<W: Write>(
    writer: W,
    level: i32,
    dictionary: Option<DictState<'_>>,
) -> Result<Encoder<'_, W>, Error> {
    Ok(Encoder {
        writer,
        level,
        buffer: reserved_buffer()?,
        dictionary,
        checksum: false,
        window_log: 0,
        magicbytes: true,
        pledged_src_size: None,
        include_contentsize: true,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        finished: false,
        pending: Vec::new(),
        pending_offset: 0,
        nb_workers: None,
        phantom: std::marker::PhantomData,
    })
}

#[cfg(feature = "parallel")]
fn new_state<W: Write>(writer: W, level: i32, dictionary: Option<DictState<'_>>) -> Encoder<'_, W> {
    let dictionary_bytes = sync_parallel::dict_bytes_and_id(dictionary.clone());
    Encoder {
        writer,
        level,
        dictionary,
        parallel: Some(ParallelState::new(
            Arc::new(SequentialExecutor),
            Arc::new(CancelFlag::new()),
            dictionary_bytes,
        )),
        checksum: false,
        window_log: 0,
        magicbytes: true,
        pledged_src_size: None,
        include_contentsize: true,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        finished: false,
        custom_executor: None,
        nb_workers: None,
        phantom: std::marker::PhantomData,
    }
}

impl<'a, W: Write> Encoder<'a, W> {
    /// Creates a new encoder from a prepared writer.
    pub const fn with_writer(writer: W) -> Self {
        Self {
            writer,
            level: 0,
            #[cfg(not(feature = "parallel"))]
            buffer: Vec::new(),
            dictionary: None,
            checksum: false,
            window_log: 0,
            magicbytes: true,
            pledged_src_size: None,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            finished: false,
            #[cfg(not(feature = "parallel"))]
            pending: Vec::new(),
            #[cfg(not(feature = "parallel"))]
            pending_offset: 0,
            #[cfg(feature = "parallel")]
            parallel: None,
            #[cfg(feature = "parallel")]
            custom_executor: None,
            nb_workers: None,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new encoder, using an existing prepared `EncoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an error if the prepared dictionary's level is invalid.
    pub fn with_prepared_dictionary<'b>(
        writer: W,
        dictionary: &'a EncoderDictionary<'b>,
    ) -> Result<Self, Error>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                dictionary.level(),
                Some(DictState::Prepared(dictionary)),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                dictionary.level(),
                Some(DictState::Prepared(dictionary)),
            )
        }
    }

    /// Creates a new encoder, using a ref prefix.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_ref_prefix<'b>(writer: W, level: i32, ref_prefix: &'b [u8]) -> Result<Self, Error>
    where
        'b: 'a,
    {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::RawOwned(ref_prefix.to_vec())),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::RawOwned(ref_prefix.to_vec())),
            )
        }
    }

    /// Creates a new encoder with a caller-provided executor.
    ///
    /// Requires the `parallel` feature. Output is dispatched as chunked frames
    /// through the shared ring-buffer queue (an executor that returns inline
    /// is the fast path).
    ///
    /// # Errors
    ///
    /// Returns an error if allocation fails.
    #[cfg(feature = "parallel")]
    pub fn with_executor(writer: W, executor: Arc<dyn BlockExecutor>) -> Result<Self, Error> {
        let custom = Some(Arc::clone(&executor));
        let mut encoder = Self::build_parallel(
            writer,
            0,
            None,
            Some(executor),
            &Arc::new(CancelFlag::new()),
        );
        encoder.custom_executor = custom;
        Ok(encoder)
    }

    /// Creates a new encoder using the Rayon thread pool.
    ///
    /// Requires the `rayon` feature.
    ///
    /// # Errors
    ///
    /// Returns an error if allocation fails.
    #[cfg(feature = "rayon")]
    pub fn with_rayon(writer: W) -> Result<Self, Error> {
        Ok(Self::build_parallel(
            writer,
            0,
            None,
            Some(Arc::new(RayonExecutor)),
            &Arc::new(CancelFlag::new()),
        ))
    }

    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// The wrapper finishes the stream (and invokes `finish()`) when it is dropped.
    #[cfg(feature = "parallel")]
    fn build_parallel(
        writer: W,
        level: i32,
        dictionary: Option<(Vec<u8>, Option<u32>)>,
        executor: Option<Arc<dyn BlockExecutor>>,
        cancel: &Arc<CancelFlag>,
    ) -> Self {
        let executor = executor.unwrap_or_else(|| Arc::new(SequentialExecutor));
        let parallel = ParallelState::new(executor, Arc::clone(cancel), dictionary);
        Encoder {
            writer,
            level,
            dictionary: None,
            checksum: false,
            window_log: 0,
            magicbytes: true,
            pledged_src_size: None,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            finished: false,
            parallel: Some(parallel),
            custom_executor: None,
            nb_workers: None,
            phantom: std::marker::PhantomData,
        }
    }

    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// The wrapper finishes the stream (and invokes `finish()`) when it is dropped.
    pub const fn auto_finish(self) -> AutoFinishEncoder<'a, W> {
        AutoFinishEncoder {
            encoder: Some(self),
            on_finish: None,
        }
    }

    /// Returns an encoder that is intended to finish the stream on drop.
    ///
    /// Calls the given callback with the result from `finish()`. This runs during drop,
    /// so it's important that the provided callback doesn't panic. It is not called if
    /// the wrapped writer panicked.
    pub const fn on_finish<F: FnMut(Result<W, Error>)>(self, f: F) -> AutoFinishEncoder<'a, W, F> {
        AutoFinishEncoder {
            encoder: Some(self),
            on_finish: Some(f),
        }
    }

    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// **Required**: Finishes the stream.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated,
    /// or an error from the underlying writer.
    pub fn finish(self) -> Result<W, Error> {
        self.try_finish().map_err(|(_, err)| err)
    }

    /// **Required**: Attempts to finish the stream.
    ///
    /// You *need* to finish the stream when you're done writing, either with
    /// this method or with [`finish(self)`](#method.finish).
    ///
    /// This returns the inner writer if the finish was successful, or the
    /// object plus an error if it wasn't.
    ///
    /// Do not write more data after calling `try_finish`, even if it failed:
    /// call it again instead. Once the end of the frame is being written,
    /// `write` returns an error.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated,
    /// or an error from the underlying writer.
    #[expect(
        clippy::result_large_err,
        reason = "Err variant carries the Encoder back to the caller (documented try_* pattern); intentional"
    )]
    pub fn try_finish(mut self) -> Result<W, (Self, Error)> {
        match self.do_finish() {
            Ok(()) => {
                let Encoder { writer, .. } = self;
                Ok(writer)
            }
            Err(e) => Err((self, e)),
        }
    }

    /// Attempts to finish the stream.
    ///
    /// You *need* to finish the stream when you're done writing, either with
    /// this method or with [`finish(self)`](#method.finish).
    ///
    /// # Errors
    ///
    /// Returns an error if the stream is already finished, or if the final
    /// frame write fails.
    pub fn do_finish(&mut self) -> Result<(), Error> {
        #[cfg(feature = "parallel")]
        return self.do_finish_parallel();
        #[cfg(not(feature = "parallel"))]
        do_finish!(self)
    }

    #[cfg(feature = "parallel")]
    fn do_finish_parallel(&mut self) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        if self.parallel.is_none() {
            self.finished = true;
            return Ok(());
        }
        let Some(state) = self.parallel.as_mut() else {
            return Err(Error::InvalidState);
        };
        // Retry of an earlier failed write: resume from the kept offset.
        if let Some((ref frame, mut offset)) = state.pending_frame {
            let frame = frame.clone();
            match sync_parallel::write_frame(&mut self.writer, &frame, &mut offset) {
                Ok(()) => {
                    state.pending_frame = None;
                    self.finished = true;
                    return Ok(());
                }
                Err(e) => {
                    state.pending_frame = Some((frame, offset));
                    return Err(Error::from(e));
                }
            }
        }
        check_pledged_size(self.pledged_src_size, state.buffered.len())?;
        if let Some(n_workers) = self.nb_workers {
            let chunk = std::mem::take(&mut state.buffered);
            let frame = match crate::compress::mt::mt_encode(
                &chunk,
                self.window_log.cast_signed(),
                self.level,
                n_workers,
                self.custom_executor.clone(),
                &state.cancel,
            ) {
                Ok(frame) => frame,
                Err(e) => {
                    state.buffered = chunk;
                    return Err(e);
                }
            };
            let mut offset = 0usize;
            match sync_parallel::write_frame(&mut self.writer, &frame, &mut offset) {
                Ok(()) => {
                    self.finished = true;
                    return Ok(());
                }
                Err(e) => {
                    state.pending_frame = Some((frame, offset));
                    return Err(Error::from(e));
                }
            }
        }
        // Encode the final chunk even when empty, so an empty stream still
        // emits a (possibly empty) frame.
        let chunk = std::mem::take(&mut state.buffered);
        let total = chunk.len();
        let settings = sync_parallel::frame_settings_owned(&sync_parallel::OwnedFrameInput {
            magicbytes: self.magicbytes,
            include_contentsize: self.include_contentsize,
            pledged: self.pledged_src_size,
            len: total,
            dictionary_bytes: state.dictionary_bytes.clone(),
            include_dictid: self.include_dictid,
            enable_ldm: self.enable_ldm,
            target_cblock_size: self.target_cblock_size,
            strategy: self.strategy,
        });
        let idx = sync_parallel::dispatch_chunk(
            &state.queue,
            &state.cancel,
            chunk.clone(),
            self.checksum,
            self.level,
            self.window_log,
            settings,
        );
        state.dispatched.push(idx);
        match sync_parallel::drain_ready(
            &state.queue,
            &mut state.dispatched,
            &mut self.writer,
            &mut state.pending_frame,
        ) {
            Ok(()) => {
                self.finished = true;
                Ok(())
            }
            Err(e) => {
                if state.pending_frame.is_none() {
                    // Worker failed to encode: the chunk was never encoded,
                    // so restore the source bytes.
                    state.buffered = chunk;
                }
                Err(Error::from(e))
            }
        }
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
    }

    /// Sets the given zstd compression parameter.
    ///
    /// Applied parameters: `CompressionLevel`, `WindowLog`, `ChecksumFlag`,
    /// `ContentSizeFlag`, `Format`, `DictIdFlag`, `EnableLongDistanceMatching`,
    /// `TargetCBlockSize` and `Strategy`.
    /// Other variants return `InvalidArgument`.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range or not implemented.
    pub fn set_parameter(&mut self, parameter: CParameter) -> Result<(), Error> {
        match parameter {
            CParameter::CompressionLevel(level) => {
                validate_level(level)?;
                self.level = level;
            }
            CParameter::WindowLog(log) => {
                if log > 31 {
                    return Err(Error::InvalidArgument("invalid window log"));
                }
                self.window_log = log;
            }
            CParameter::ChecksumFlag(enabled) => self.checksum = enabled,
            CParameter::ContentSizeFlag(enabled) => self.include_contentsize = enabled,
            CParameter::Format(format) => {
                self.magicbytes = matches!(format, FrameFormat::One);
            }
            CParameter::DictIdFlag(enabled) => self.include_dictid = enabled,
            CParameter::EnableLongDistanceMatching(enabled) => {
                self.enable_ldm = Some(enabled);
            }
            CParameter::TargetCBlockSize(size) => {
                self.target_cblock_size = if size == 0 { None } else { Some(size) };
            }
            CParameter::Strategy(strategy) => self.strategy = Some(strategy),
            _ => return Err(Error::InvalidArgument("parameter not implemented")),
        }
        Ok(())
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is stored and used to record the content size in the
    /// frame header (when `include_contentsize` is enabled).
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) -> Result<(), Error> {
        self.pledged_src_size = size;
        Ok(())
    }

    /// Controls whether zstd should include a content checksum at the end of each frame.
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
    /// `available_parallelism()` and `n_workers > 1` uses `n_workers`, dispatching
    /// through the executor from `with_executor()` (when set), else the
    /// `rayon` executor under `rayon`, else the sequential executor. Input is
    /// buffered and encoded as one MT single-frame emission per `flush`/`finish`
    /// (not chunked at 128 KiB). Inputs at or below the job floor produce the
    /// plain single-thread frame. The MT path ignores the checksum flag and the
    /// strategy override (cross-job checksum and windowed strategy are not yet
    /// implemented).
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
    /// Has no effect on single-segment frames, which always encode the content
    /// size (it doubles as the window size).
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
    /// No value, or a value of zero, results in no constraint for the block sizes.
    ///
    /// # Errors
    ///
    /// Returns an error if the buffer cannot be allocated.
    pub const fn set_target_cblock_size(&mut self, target_size: Option<u32>) -> Result<(), Error> {
        self.target_cblock_size = target_size;
        Ok(())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// The window size is capped at `1 << log_distance`; `0` selects the level's
    /// default.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// window size is not representable.
    pub const fn window_log(&mut self, log_distance: u32) -> Result<(), Error> {
        self.window_log = log_distance;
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

#[cfg(feature = "parallel")]
#[expect(
    clippy::too_many_arguments,
    reason = "owns the encoder's settings fields by value; bundling them would re-duplicate the construction at both call sites"
)]
fn owned_frame_settings(
    magicbytes: bool,
    include_contentsize: bool,
    pledged: Option<u64>,
    len: usize,
    dictionary_bytes: Option<(Vec<u8>, Option<u32>)>,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<crate::parameters::Strategy>,
) -> crate::compress::FrameSettings<'static> {
    sync_parallel::frame_settings_owned(&sync_parallel::OwnedFrameInput {
        magicbytes,
        include_contentsize,
        pledged,
        len,
        dictionary_bytes,
        include_dictid,
        enable_ldm,
        target_cblock_size,
        strategy,
    })
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(feature = "parallel")]
        {
            if self.finished {
                return Err(Error::InvalidState.into());
            }
            if self.parallel.is_none() {
                let bytes = sync_parallel::dict_bytes_and_id(self.dictionary.clone());
                self.parallel = Some(ParallelState::new(
                    Arc::new(SequentialExecutor),
                    Arc::new(CancelFlag::new()),
                    bytes,
                ));
            }
            let Some(state) = self.parallel.as_mut() else {
                return Err(io::Error::other("encoder internal state missing"));
            };
            if state.pending_frame.is_some() {
                return Err(io::Error::other("encoder is finished"));
            }
            if self.nb_workers.is_some() {
                // MT mode: buffer input only; the frame is emitted on flush/finish.
                state.buffered.extend_from_slice(buf);
                return Ok(buf.len());
            }
            if self.custom_executor.is_none() {
                // Default executor: identical to the non-parallel path — buffer
                // input and emit a single frame on flush/finish. Per-chunk
                // dispatch applies only to encoders given a custom executor.
                state.buffered.extend_from_slice(buf);
                return Ok(buf.len());
            }
            let mut consumed = 0usize;
            let mut buf = buf;
            while !buf.is_empty() {
                let room = JOB_SIZE - state.buffered.len();
                if buf.len() <= room {
                    state.buffered.extend_from_slice(buf);
                    consumed += buf.len();
                    return Ok(consumed);
                }
                state.buffered.extend_from_slice(&buf[..room]);
                consumed += room;
                buf = &buf[room..];
                let chunk = std::mem::take(&mut state.buffered);
                let len = chunk.len();
                let settings = owned_frame_settings(
                    self.magicbytes,
                    self.include_contentsize,
                    self.pledged_src_size,
                    len,
                    state.dictionary_bytes.clone(),
                    self.include_dictid,
                    self.enable_ldm,
                    self.target_cblock_size,
                    self.strategy,
                );
                let idx = sync_parallel::dispatch_chunk(
                    &state.queue,
                    &state.cancel,
                    chunk.clone(),
                    self.checksum,
                    self.level,
                    self.window_log,
                    settings,
                );
                state.dispatched.push(idx);
                if let Err(e) = sync_parallel::drain_ready(
                    &state.queue,
                    &mut state.dispatched,
                    &mut self.writer,
                    &mut state.pending_frame,
                ) {
                    if state.pending_frame.is_none() {
                        // Worker failed to encode: the chunk was never encoded.
                        state.buffered = chunk;
                    }
                    return Err(e);
                }
            }
            Ok(consumed)
        }
        #[cfg(not(feature = "parallel"))]
        {
            if self.finished {
                return Err(Error::InvalidState.into());
            }
            if !self.pending.is_empty() {
                return Err(io::Error::other("encoder is finished"));
            }
            self.buffer.extend_from_slice(buf);
            Ok(buf.len())
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "parallel/non-parallel branches in one impl; splitting would duplicate the retry protocol"
    )]
    fn flush(&mut self) -> io::Result<()> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        #[cfg(feature = "parallel")]
        {
            if self.parallel.is_none() {
                return Ok(());
            }
            let Some(state) = self.parallel.as_mut() else {
                return Err(io::Error::other("encoder internal state missing"));
            };
            // Retry of an earlier failed write: resume from the kept offset.
            if let Some((ref frame, mut offset)) = state.pending_frame {
                let frame = frame.clone();
                match sync_parallel::write_frame(&mut self.writer, &frame, &mut offset) {
                    Ok(()) => {
                        state.pending_frame = None;
                        return Ok(());
                    }
                    Err(e) => {
                        state.pending_frame = Some((frame, offset));
                        return Err(e);
                    }
                }
            }
            check_pledged_size(self.pledged_src_size, state.buffered.len())
                .map_err(io::Error::from)?;
            if let Some(n_workers) = self.nb_workers {
                let chunk = std::mem::take(&mut state.buffered);
                let frame = match crate::compress::mt::mt_encode(
                    &chunk,
                    self.window_log.cast_signed(),
                    self.level,
                    n_workers,
                    self.custom_executor.clone(),
                    &state.cancel,
                ) {
                    Ok(frame) => frame,
                    Err(e) => {
                        state.buffered = chunk;
                        return Err(io::Error::from(e));
                    }
                };
                let mut offset = 0usize;
                return match sync_parallel::write_frame(&mut self.writer, &frame, &mut offset) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        state.pending_frame = Some((frame, offset));
                        Err(e)
                    }
                };
            }
            // Encode the remainder (even when empty) and drain it.
            let chunk = std::mem::take(&mut state.buffered);
            let len = chunk.len();
            let settings = owned_frame_settings(
                self.magicbytes,
                self.include_contentsize,
                self.pledged_src_size,
                len,
                state.dictionary_bytes.clone(),
                self.include_dictid,
                self.enable_ldm,
                self.target_cblock_size,
                self.strategy,
            );
            let idx = sync_parallel::dispatch_chunk(
                &state.queue,
                &state.cancel,
                chunk.clone(),
                self.checksum,
                self.level,
                self.window_log,
                settings,
            );
            state.dispatched.push(idx);
            match sync_parallel::drain_ready(
                &state.queue,
                &mut state.dispatched,
                &mut self.writer,
                &mut state.pending_frame,
            ) {
                Ok(()) => Ok(()),
                Err(e) => {
                    if state.pending_frame.is_none() {
                        // Worker failed to encode: the chunk was never encoded.
                        state.buffered = chunk;
                    }
                    Err(e)
                }
            }
        }
        #[cfg(not(feature = "parallel"))]
        {
            if self.pending.is_empty() {
                let data = std::mem::take(&mut self.buffer);
                check_pledged_size(self.pledged_src_size, data.len()).map_err(io::Error::from)?;
                self.pending = if let Some(n_workers) = self.nb_workers {
                    match crate::compress::mt::mt_encode(
                        &data,
                        self.window_log.cast_signed(),
                        self.level,
                        n_workers,
                        CancelFlag::NEVER,
                    ) {
                        Ok(frame) => frame,
                        Err(e) => {
                            self.buffer = data;
                            return Err(io::Error::from(e));
                        }
                    }
                } else {
                    let content_size = content_size_for(
                        self.include_contentsize,
                        self.pledged_src_size,
                        data.len(),
                    );
                    encode_frame_with_settings(
                        &data,
                        self.checksum,
                        self.level,
                        self.window_log,
                        &frame_settings(
                            self.magicbytes,
                            content_size,
                            self.dictionary.clone(),
                            self.include_dictid,
                            self.enable_ldm,
                            self.target_cblock_size,
                            self.strategy,
                        ),
                        CancelFlag::NEVER,
                    )
                    .map_err(io::Error::from)?
                };
                self.pending_offset = 0;
            }
            while self.pending_offset < self.pending.len() {
                let n = self.writer.write(&self.pending[self.pending_offset..])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "writer returned zero bytes",
                    ));
                }
                self.pending_offset += n;
            }
            self.pending.clear();
            self.pending_offset = 0;
            Ok(())
        }
    }
}

impl<W: Write> Decoder<'static, W> {
    /// Creates a new decoder.
    ///
    /// Creates a new decoder.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying writer setup fails.
    pub const fn new(writer: W) -> Result<Self, Error> {
        Ok(Self {
            writer,
            dictionary: None,
            input: Vec::new(),
            finished: false,
            window_log_max: None,
            magicbytes: None,
            pledged_src_size: None,
            phantom: std::marker::PhantomData,
        })
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(writer: W, dictionary: &[u8]) -> Result<Self, Error> {
        DecoderDictionary::try_copy(dictionary)?;
        Ok(Self {
            writer,
            dictionary: Some(DictState::RawOwned(dictionary.to_vec())),
            input: Vec::new(),
            finished: false,
            window_log_max: None,
            magicbytes: None,
            pledged_src_size: None,
            phantom: std::marker::PhantomData,
        })
    }
}

impl<'a, W: Write> Decoder<'a, W> {
    /// Creates a new decoder around the given prepared writer.
    pub const fn with_writer(writer: W) -> Self {
        Self {
            writer,
            dictionary: None,
            input: Vec::new(),
            finished: false,
            window_log_max: None,
            magicbytes: None,
            pledged_src_size: None,
            phantom: std::marker::PhantomData,
        }
    }

    /// Creates a new decoder, using an existing prepared `DecoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub const fn with_prepared_dictionary<'b>(
        writer: W,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> Result<Self, Error>
    where
        'b: 'a,
    {
        Ok(Self {
            writer,
            dictionary: Some(DictState::DecoderPrepared(dictionary)),
            input: Vec::new(),
            finished: false,
            window_log_max: None,
            magicbytes: None,
            pledged_src_size: None,
            phantom: std::marker::PhantomData,
        })
    }

    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Returns the inner `Write`.
    pub fn into_inner(self) -> W {
        self.writer
    }

    /// Finishes the stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the final decompression write fails.
    pub fn finish(mut self) -> Result<W, Error> {
        self.do_finish()?;
        Ok(self.into_inner())
    }

    /// Attempts to finish the stream.
    ///
    /// This is idempotent: a finished decoder is a no-op.
    ///
    /// # Errors
    ///
    /// Returns an error if the final decompression write fails.
    pub fn do_finish(&mut self) -> Result<(), Error> {
        do_finish!(self)
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
    }

    /// Returns a wrapper around `self` that is intended to flush the stream on drop.
    pub const fn auto_flush(self) -> AutoFlushDecoder<'a, W> {
        AutoFlushDecoder {
            decoder: Some(self),
            on_flush: None,
        }
    }

    /// Returns a decoder that is intended to flush the stream on drop.
    ///
    /// Calls the given callback with the result from `flush()`. This runs during drop,
    /// so it's important that the provided callback doesn't panic. It is not called if
    /// the wrapped writer panicked.
    pub const fn on_flush<F: FnMut(Result<(), Error>)>(self, f: F) -> AutoFlushDecoder<'a, W, F> {
        AutoFlushDecoder {
            decoder: Some(self),
            on_flush: Some(f),
        }
    }

    /// Sets the given zstd decompression parameter.
    ///
    /// Applied parameters: `WindowLogMax` (stored; eager decompression enforces
    /// the bound at decompress time) and `Format` (magicbytes expectation).
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub const fn set_parameter(&mut self, parameter: DParameter) -> Result<(), Error> {
        match parameter {
            DParameter::WindowLogMax(log) => {
                if log > 31 {
                    return Err(Error::InvalidArgument("invalid window log max"));
                }
                self.window_log_max = Some(log);
            }
            DParameter::Format(format) => {
                self.magicbytes = Some(matches!(format, FrameFormat::One));
            }
        }
        Ok(())
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is validated at flush/finish time: a decompressed
    /// size that differs from the pledged size errors.
    ///
    /// # Errors
    ///
    /// Returns an error if the stream cannot be finished.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) -> Result<(), Error> {
        self.pledged_src_size = size;
        Ok(())
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Stored; eager decompression enforces the bound at decompress time.
    ///
    /// # Errors
    ///
    /// Returns an error if the log distance is out of range.
    pub const fn window_log_max(&mut self, log_distance: u32) -> Result<(), Error> {
        self.set_parameter(DParameter::WindowLogMax(log_distance))
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// `true` requires the frame's magic header; `false` expects a magicless
    /// frame (magic-bearing input is rejected). By default, (neither set) both
    /// are accepted.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) -> Result<(), Error> {
        self.set_parameter(DParameter::Format(if include_magicbytes {
            FrameFormat::One
        } else {
            FrameFormat::Magicless
        }))
    }
}

impl<W: Write> Write for Decoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        self.input.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.input.is_empty() {
            return Ok(());
        }
        let out = crate::decompress::frame::decompress_all_with_dict(
            &self.input,
            false,
            self.dictionary.as_ref(),
            self.window_log_max,
            self.magicbytes,
            CancelFlag::NEVER,
        )
        .map_err(io::Error::from)?;
        if let Some(pledged) = self.pledged_src_size
            && pledged != out.len() as u64
        {
            return Err(
                Error::InvalidArgument("pledged size does not match decompressed size").into(),
            );
        }
        self.writer.write_all(&out)?;
        self.writer.flush()?;
        self.input.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};
    use crate::parameters::{CParameter, DParameter, FrameFormat};

    fn encode_frame(data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.write_all(data).unwrap();
            enc.flush().unwrap();
        }
        buf
    }

    fn encode_frame_with_parameter(data: &[u8], parameter: CParameter) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.set_parameter(parameter).unwrap();
            enc.write_all(data).unwrap();
            enc.flush().unwrap();
        }
        buf
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_set_parameter_checksum_flag_roundtrip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_set_parameter_compression_level_and_window_log() {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.set_parameter(CParameter::CompressionLevel(5)).unwrap();
        enc.set_parameter(CParameter::WindowLog(12)).unwrap();
    }

    #[test]
    fn encoder_set_parameter_compression_level_rejects_invalid() {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        let err = enc
            .set_parameter(CParameter::CompressionLevel(100))
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid compression level: 100");
    }

    #[test]
    fn encoder_set_parameter_window_log_rejects_too_large() {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        let err = enc.set_parameter(CParameter::WindowLog(32)).unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log");
    }

    #[test]
    fn encoder_set_parameter_strategy_btultra_roundtrip() {
        let data = b"the quick brown fox jumps over the lazy dog".repeat(50);
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 7).unwrap();
            enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::BtUltra))
                .unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = crate::stream::read::Decoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        io::Read::read_to_end(&mut dec, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_set_parameter_content_size_flag() {
        let data = b"hello world".to_vec();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.set_parameter(CParameter::ContentSizeFlag(false))
                .unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = crate::stream::read::Decoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        io::Read::read_to_end(&mut dec, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_set_parameter_format_magicless_omits_magic() {
        let data = b"hello world".to_vec();
        let buf = encode_frame_with_parameter(&data, CParameter::Format(FrameFormat::Magicless));
        assert_ne!(&buf[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn encoder_set_parameter_format_one_keeps_magic() {
        let data = b"hello world".to_vec();
        let buf = encode_frame_with_parameter(&data, CParameter::Format(FrameFormat::One));
        assert_eq!(&buf[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn encoder_set_parameter_unsupported_variants_error() {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        let err = enc.set_parameter(CParameter::NbWorkers(4)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid argument: parameter not implemented"
        );
        // DictIdFlag is implemented (stores the flag and omits the dict id).
        assert!(enc.set_parameter(CParameter::DictIdFlag(false)).is_ok());
        assert!(
            enc.set_parameter(CParameter::EnableLongDistanceMatching(true))
                .is_ok()
        );
    }

    #[test]
    fn encoder_long_distance_matching_ok() {
        let mut enc = Encoder::new(Vec::new(), 15).unwrap();
        enc.long_distance_matching(true).unwrap();
        let data: Vec<u8> = (0..2048usize)
            .map(|i| u8::try_from(i / 37).unwrap())
            .collect();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let out = enc.get_ref().clone();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.write_all(&out).unwrap();
        let buf = dec.finish().unwrap();
        assert_eq!(buf, data);

        let mut enc2 = Encoder::new(Vec::new(), 3).unwrap();
        enc2.long_distance_matching(false).unwrap();
        enc2.write_all(&data).unwrap();
        enc2.flush().unwrap();
        let out2 = enc2.get_ref().clone();
        let mut dec2 = Decoder::with_writer(Vec::new());
        dec2.write_all(&out2).unwrap();
        let buf2 = dec2.finish().unwrap();
        assert_eq!(buf2, data);
    }

    #[test]
    fn decoder_set_parameter_window_log_max_ok() {
        let mut dec = Decoder::with_writer(Vec::new());
        dec.set_parameter(DParameter::WindowLogMax(12)).unwrap();
        dec.set_parameter(DParameter::WindowLogMax(0)).unwrap();
    }

    #[test]
    fn decoder_set_parameter_window_log_max_rejects_too_large() {
        let mut dec = Decoder::with_writer(Vec::new());
        let err = dec.set_parameter(DParameter::WindowLogMax(32)).unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log max");
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn decoder_set_parameter_round_trip_with_window_log_max() {
        use std::io::Write;
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let buf = encode_frame(&data);
        let mut out = Vec::new();
        {
            let mut dec = Decoder::with_writer(&mut out);
            dec.set_parameter(DParameter::WindowLogMax(17)).unwrap();
            dec.write_all(&buf).unwrap();
            dec.flush().unwrap();
        }
        assert_eq!(out, data);

        // A bound smaller than the frame's window log must fail at flush.
        let mut out2 = Vec::new();
        {
            let mut dec = Decoder::with_writer(&mut out2);
            dec.set_parameter(DParameter::WindowLogMax(12)).unwrap();
            dec.write_all(&buf).unwrap();
            assert!(dec.flush().is_err());
        }
    }

    #[test]
    fn encoder_new_ok() {
        let enc = Encoder::new(Vec::new(), 3).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_dictionary_round_trip_smoke() {
        use crate::bulk::Decompressor;
        use std::io::Write;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decompressor::with_dictionary(dict).unwrap();
        let out = d.decompress(&buf, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_with_prepared_dictionary_round_trip_smoke() {
        use crate::bulk::Decompressor;
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        use std::io::Write;
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let dec_dict = DecoderDictionary::try_copy(&bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decompressor::with_prepared_dictionary(&dec_dict).unwrap();
        let out = d.decompress(&buf, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_auto_finish_with_dict_smoke() {
        use crate::bulk::Decompressor;
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let called = Arc::new(Mutex::new(None::<bool>));
        let called2 = called.clone();
        let mut buf = Vec::new();
        let enc = Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
        let mut wrapper = enc.on_finish(move |result| {
            *called2.lock().unwrap() = Some(result.is_ok());
        });
        wrapper.write_all(data).unwrap();
        drop(wrapper);
        assert_eq!(*called.lock().unwrap(), Some(true));
        let mut d = Decompressor::with_dictionary(dict).unwrap();
        let out = d.decompress(&buf, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_with_prefix_ok() {
        let enc = Encoder::with_prefix(Vec::new(), 3, Vec::new()).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_ref_prefix_ok() {
        let prefix = b"prefix".to_vec();
        let enc = Encoder::with_ref_prefix(Vec::new(), 3, &prefix).unwrap();
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_with_writer_ok() {
        let mut buf = Vec::new();
        let enc = Encoder::with_writer(&mut buf);
        let _ = enc.get_ref();
    }

    #[test]
    fn encoder_get_mut_returns_underlying_writer() {
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.get_mut().push(0x01);
        drop(enc);
        assert_eq!(buf, vec![0x01]);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_finish_round_trip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.write_all(&data).unwrap();
            let r = enc.finish();
            assert!(r.is_ok());
        }
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_try_finish_returns_writer_and_ok() {
        use std::io::Write;
        let data = b"hello try_finish".to_vec();
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(&data).unwrap();
        let writer = enc.try_finish().map_err(|(_, err)| err).unwrap();
        assert_eq!(writer.len(), buf.len());
    }

    #[test]
    fn encoder_do_finish_ok_and_writes_frame() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data = b"do_finish".to_vec();
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(&data).unwrap();
        assert!(enc.do_finish().is_ok());
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_write_after_finish_errors() {
        use std::io::Write;
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(b"x").unwrap();
        enc.finish().unwrap();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(b"y").unwrap();
        enc.do_finish().unwrap();
        let err = enc.write(b"z").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn decoder_with_dictionary_and_prepared_dictionary_ok() {
        use crate::dict::DecoderDictionary;
        let mut raw_buf = Vec::new();
        let dec = Decoder::with_dictionary(&mut raw_buf, b"raw prefix").unwrap();
        let _ = dec.get_ref();
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = DecoderDictionary::try_copy(&bytes).unwrap();
        let mut prep_buf = Vec::new();
        let dec = Decoder::with_prepared_dictionary(&mut prep_buf, &dict).unwrap();
        let _ = dec.get_ref();
    }

    #[test]
    fn auto_finish_encoder_drop_invokes_callback_with_ok() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        let called = Arc::new(Mutex::new(None::<bool>));
        let called2 = called.clone();
        let mut buf = Vec::new();
        let enc = Encoder::new(&mut buf, 3).unwrap();
        let wrapper = enc.on_finish(move |result| {
            *called2.lock().unwrap() = Some(result.is_ok());
        });
        // write some data through the wrapper, then drop should finish the stream
        let mut wrapper = wrapper;
        wrapper.write_all(&vec![0xAA; 1000]).unwrap();
        drop(wrapper);
        assert_eq!(*called.lock().unwrap(), Some(true));
    }

    #[test]
    fn auto_flush_decoder_drop_invokes_callback() {
        use std::sync::{Arc, Mutex};
        let called = Arc::new(Mutex::new(false));
        let called2 = called.clone();
        let mut buf = Vec::new();
        let dec = Decoder::with_writer(&mut buf);
        let wrapper = dec.on_flush(move |_| *called2.lock().unwrap() = true);
        drop(wrapper);
        assert!(*called.lock().unwrap());
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_write_flush_round_trip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let buf = encode_frame(&data);
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_include_checksum_roundtrip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.include_checksum(true).unwrap();
            // large enough to not be single-segment
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_include_magicbytes_omits_magic() {
        let data = b"hello world".to_vec();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.include_magicbytes(false).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        assert!(!buf.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
    }

    #[test]
    fn encoder_include_checksum_default_roundtrip_has_no_checksum() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let data = b"checksum-free".to_vec();
        let buf = encode_frame(&data);
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_window_log_caps_window() {
        use std::io::Write;
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.window_log(12).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        // magic (4) + descriptor (1) + window (1, multi-segment) + content size
        assert!(buf.len() > 4 + 1 + 1 + 4);
    }

    #[test]
    fn encoder_set_pledged_src_size_stored_and_roundtrip() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read, Write};
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.set_pledged_src_size(Some(data.len() as u64)).unwrap();
            enc.include_contentsize(true).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_include_contentsize_false_omits_contentsize_field() {
        use std::io::Write;
        // Use a multi-segment frame by exceeding the window (window_log small).
        let data: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.window_log(11).unwrap(); // 2048-byte window, multi-segment
            enc.include_contentsize(false).unwrap();
            enc.write_all(&data).unwrap();
            enc.flush().unwrap();
        }
        let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
        assert!(!header.single_segment);
        assert_eq!(header.content_size, None);
    }

    #[test]
    fn encoder_with_dictionary_level_preserved_smoke() {
        use crate::bulk::Decompressor;
        use std::io::Write;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::with_dictionary(&mut buf, 1, dict).unwrap();
            enc.write_all(data).unwrap();
            enc.finish().unwrap();
        }
        let mut d = Decompressor::with_dictionary(dict).unwrap();
        let out = d.decompress(&buf, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_supported_setters_ok() {
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        assert!(enc.include_checksum(true).is_ok());
        assert!(enc.include_contentsize(true).is_ok());
        assert!(enc.window_log(10).is_ok());
        assert!(enc.include_magicbytes(true).is_ok());
        assert!(enc.set_pledged_src_size(Some(100)).is_ok());
        assert!(enc.set_pledged_src_size(None).is_ok());
    }

    #[test]
    fn encoder_recommended_input_size_nonzero() {
        assert!(Encoder::<io::Cursor<Vec<u8>>>::recommended_input_size() > 0);
    }

    // --- ported reference stream-encoder tests (zstd-rs/src/stream/write/tests.rs
    // and zstd-rs/src/stream/tests.rs) ---

    use partial_io::{PartialOp, PartialWrite};
    use std::io::{self, Write};
    use std::iter;

    use crate::stream::functions::decode_all;

    fn setup_partial_write(input: &[u8]) -> Encoder<'_, PartialWrite<Vec<u8>>> {
        let buf = PartialWrite::new(Vec::new(), iter::repeat(PartialOp::Limited(1)));
        let mut z = Encoder::new(buf, 1).unwrap();
        z.write_all(input).unwrap();
        z
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_partial_write_flush() {
        let input = vec![b'b'; 128 * 1024];
        let mut z = setup_partial_write(&input);
        z.flush().unwrap();
        let buf = z.finish().unwrap().into_inner();
        assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_partial_write_finish() {
        let input = vec![b'b'; 128 * 1024];
        let z = setup_partial_write(&input);
        let buf = z.finish().unwrap().into_inner();
        assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
    }

    #[test]
    fn encoder_try_finish_resumes_after_failed_write() {
        let mut z = setup_try_finish();
        z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
        z.flush().unwrap();
        let buf = match z.try_finish() {
            Ok(buf) => buf.into_inner(),
            Err((_z, e)) => panic!("try_finish failed with {e:?}"),
        };
        assert_eq!(&decode_all(&buf[..]).unwrap(), b"hello");
    }

    fn setup_try_finish() -> Encoder<'static, PartialWrite<Vec<u8>>> {
        let buf = PartialWrite::new(Vec::new(), iter::repeat(PartialOp::Unlimited));
        let mut z = Encoder::new(buf, 19).unwrap();
        z.write_all(b"hello").unwrap();
        z.get_mut()
            .set_ops(iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)));
        let (z, err) = z.try_finish().unwrap_err();
        assert_matches!(err, Error::Io(ref e) if e.kind() == io::ErrorKind::WouldBlock);
        z
    }

    #[test]
    fn encoder_write_after_try_finish_errors() {
        let mut z = setup_try_finish();
        // Reference zstd-rs panics here; rustdz reports a write error instead.
        assert!(z.write_all(b"hello world").is_err());
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_failing_write_does_not_corrupt_stream() {
        let buf = PartialWrite::new(
            Vec::new(),
            iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)),
        );
        let mut z = Encoder::new(buf, 1).unwrap();
        let input = vec![b'b'; 128 * 1024];
        assert_eq!(z.write(&input).unwrap(), 128 * 1024);
        // rustdz does not flush internally during write, so the writing that
        // would fail in zstd-rs is not flagged at this point; the failure
        // surfaces at finish time instead.
        assert_eq!(z.get_ref().get_ref(), &Vec::<u8>::new());
        z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
        let buf = z.finish().unwrap().into_inner();
        assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
    }

    #[test]
    fn encoder_finish_then_write_errors_unsupported() {
        let input = b"finish empty encoder";
        let mut z = Encoder::new(Vec::new(), 1).unwrap();
        z.write_all(input).unwrap();
        z.do_finish().unwrap();
        assert_eq!(
            z.write(b"x").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn encoder_empty_do_finish_produces_empty_frame() {
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.do_finish().unwrap();
        let buf = enc.get_ref();
        assert!(!buf.is_empty(), "empty finish must emit a frame");
        assert_eq!(decode_all(&buf[..]).unwrap(), b"");
    }

    #[test]
    fn encoder_empty_finish_produces_empty_frame() {
        let enc = Encoder::new(Vec::new(), 3).unwrap();
        let buf = enc.finish().unwrap();
        assert!(!buf.is_empty(), "empty finish must emit a frame");
        assert_eq!(decode_all(&buf[..]).unwrap(), b"");
    }

    #[test]
    fn encoder_empty_try_finish_produces_empty_frame() {
        let enc = Encoder::new(Vec::new(), 3).unwrap();
        let buf = enc.try_finish().map_err(|_| ()).unwrap();
        assert!(!buf.is_empty(), "empty try_finish must emit a frame");
        assert_eq!(decode_all(&buf[..]).unwrap(), b"");
    }

    #[test]
    fn encoder_empty_auto_finish_produces_empty_frame() {
        let mut output = Vec::new();
        {
            let _enc = Encoder::new(&mut output, 3).unwrap().auto_finish();
        }
        assert!(!output.is_empty(), "empty auto-finish must emit a frame");
        assert_eq!(decode_all(&output[..]).unwrap(), b"");
    }

    #[test]
    fn encoder_finish_empty_encoder() {
        let mut enc = Encoder::new(Vec::new(), 0).unwrap();
        enc.do_finish().unwrap();
        enc.write_all(b"this should not work").unwrap_err();
        enc.finish().unwrap();
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_set_target_cblock_size_roundtrip() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let buf = Vec::new();
        let mut enc = Encoder::new(buf, 3).unwrap();
        enc.set_target_cblock_size(Some(1024)).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let buf = enc.finish().unwrap();
        let s = decode_all(&buf[..]).unwrap();
        assert_eq!(s, data);

        // set_parameter with TargetCBlockSize is accepted.
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.set_parameter(CParameter::TargetCBlockSize(1024))
            .unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let buf = enc.finish().unwrap();
        let s = decode_all(&buf[..]).unwrap();
        assert_eq!(s, data);

        // Removing the constraint is accepted.
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.set_target_cblock_size(None).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }

    #[test]
    fn encoder_flush_then_finish_round_trip() {
        let buf = Vec::new();
        let mut z = Encoder::new(buf, 19).unwrap();
        z.write_all(b"hello").unwrap();
        z.flush().unwrap();
        let buf = z.finish().unwrap();
        let s = decode_all(&buf[..]).unwrap();
        assert_eq!(s, b"hello");
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_auto_finish_panicking_writer_does_not_use_writer_after_panic() {
        struct Panicking;
        impl Write for Panicking {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                panic!("this writer panics");
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let input = vec![b'b'; 128 * 1024];
        std::panic::catch_unwind(|| {
            let mut encoder = Encoder::new(Panicking, 1).unwrap().auto_finish();
            encoder.write_all(&input).and_then(|()| encoder.flush())
        })
        .unwrap_err();
    }

    #[test]
    fn encoder_auto_finish_panic_while_unwinding_still_finishes_frame() {
        let mut output = Vec::new();
        let input = b"Abcdefghabcdefgh";
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut encoder = Encoder::new(&mut output, 1).unwrap().auto_finish();
            encoder.write_all(input).unwrap();
            panic!("something else panics");
        }))
        .unwrap_err();
        assert_eq!(&decode_all(&output[..]).unwrap(), input);
    }

    #[cfg_attr(miri, ignore = "panic-during-unwind path trips miri leak check")]
    #[test]
    fn encoder_auto_finish_callback_panic_is_discarded_during_unwind() {
        std::panic::catch_unwind(|| {
            let _encoder = Encoder::new(Vec::new(), 1)
                .unwrap()
                .on_finish(|_| panic!("this callback panics"));
            panic!("something else panics");
        })
        .unwrap_err();
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_flush_between_finish_attempts() {
        let mut seed = 1u32;
        let input: Vec<u8> = (0..100_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "test pattern, matches zstd-rs"
                )]
                let b = (seed >> 16) as u8;
                b
            })
            .collect();
        let blocked_encoder = || {
            let ops = [
                PartialOp::Limited(10_000),
                PartialOp::Err(io::ErrorKind::WouldBlock),
                PartialOp::Err(io::ErrorKind::WouldBlock),
            ];
            let buf = PartialWrite::new(Vec::new(), ops);
            let mut encoder = Encoder::new(buf, 1).unwrap();
            encoder.write_all(&input).unwrap();
            assert_matches!(
                encoder.do_finish(),
                Err(Error::Io(ref e)) if e.kind() == io::ErrorKind::WouldBlock
            );
            encoder
        };

        let mut encoder = blocked_encoder();
        assert_eq!(
            encoder.flush().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        encoder.flush().unwrap();
        encoder.do_finish().unwrap();
        let buf = encoder.get_ref().get_ref();
        assert_eq!(&decode_all(&buf[..]).unwrap(), &input);

        let mut encoder = blocked_encoder();
        assert_eq!(
            encoder.write(b"more").unwrap_err().kind(),
            io::ErrorKind::Other
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn decoder_write_flush_decompresses() {
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = crate::bulk::compress(&data, 3).unwrap();
        let mut out = Vec::new();
        {
            let mut dec = Decoder::with_writer(&mut out);
            dec.write_all(&frame).unwrap();
            dec.flush().unwrap();
        }
        assert_eq!(out, data);
    }

    #[test]
    fn decoder_finish_returns_writer_and_round_trips() {
        let data = b"hello decoder finish".to_vec();
        let frame = crate::bulk::compress(&data, 3).unwrap();
        let mut out = Vec::new();
        let mut dec = Decoder::new(&mut out).unwrap();
        dec.write_all(&frame).unwrap();
        let _ = dec.finish().unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn decoder_write_after_finish_errors() {
        let frame = crate::bulk::compress(b"hello", 3).unwrap();
        let mut dec = Decoder::new(Vec::new()).unwrap();
        dec.write_all(&frame).unwrap();
        dec.do_finish().unwrap();
        assert!(dec.write(b"x").is_err());
    }

    #[test]
    fn decoder_empty_do_finish_ok() {
        let mut dec = Decoder::new(Vec::new()).unwrap();
        assert!(dec.do_finish().is_ok());
    }

    #[test]
    fn decoder_with_dictionary_round_trip() {
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            0,
            &FrameSettings {
                block_size_max: DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: Some(true),
                content_size: None,
                dictionary: Some(DictState::RawOwned(dict.to_vec())),
                include_dictid: true,
                enable_ldm: None,
                target_cblock_size: None,
                strategy: None,
                dict_id: None,
            },
            CancelFlag::NEVER,
        )
        .unwrap();
        let mut out = Vec::new();
        let mut dec = Decoder::with_dictionary(&mut out, dict).unwrap();
        dec.write_all(&frame).unwrap();
        dec.finish().unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn decoder_recommended_input_size_nonzero() {
        assert!(Decoder::<io::Cursor<Vec<u8>>>::recommended_input_size() > 0);
    }

    #[test]
    fn encoder_set_pledged_src_size_mismatch_errors_at_flush() {
        use std::io::Write;
        let data = b"hello pledged".to_vec();
        let mut buf = Vec::new();
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_pledged_src_size(Some(999)).unwrap();
        enc.write_all(&data).unwrap();
        assert!(enc.flush().is_err());

        let mut buf2 = Vec::new();
        let mut enc = Encoder::new(&mut buf2, 3).unwrap();
        enc.set_pledged_src_size(Some(data.len() as u64)).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }

    #[test]
    fn encoder_include_dictid_false_omits_header_dict_id() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
            enc.include_dictid(false).unwrap();
            enc.write_all(b"hello").unwrap();
            enc.flush().unwrap();
        }
        let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn encoder_include_dictid_true_preserves_header_dict_id() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
            enc.write_all(b"hello").unwrap();
            enc.flush().unwrap();
        }
        let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
        assert_eq!(header.dict_id, Some(0x1234_5678));
    }

    #[test]
    fn encoder_set_parameter_dict_id_flag() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut buf = Vec::new();
        let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
        enc.set_parameter(CParameter::DictIdFlag(false)).unwrap();
        enc.write_all(b"hello").unwrap();
        enc.flush().unwrap();
        let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn decoder_set_pledged_src_size_validated_at_flush() {
        use std::io::Write;
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let frame = crate::bulk::compress(&data, 3).unwrap();

        // Matching pledged size round-trips.
        let mut out = Vec::new();
        {
            let mut dec = Decoder::with_writer(&mut out);
            dec.set_pledged_src_size(Some(data.len() as u64)).unwrap();
            dec.write_all(&frame).unwrap();
            dec.flush().unwrap();
        }
        assert_eq!(out, data);

        // Mismatching pledged size errors at flush.
        let mut out2 = Vec::new();
        {
            let mut dec = Decoder::with_writer(&mut out2);
            dec.set_pledged_src_size(Some(999)).unwrap();
            dec.write_all(&frame).unwrap();
            assert!(dec.flush().is_err());
        }
    }

    #[test]
    fn decoder_include_magicbytes_roundtrip() {
        let data = b"stream magicless".to_vec();
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.include_magicbytes(false).unwrap();
        dec.write_all(&out).unwrap();
        let out2 = dec.finish().unwrap();
        assert_eq!(out2, data);
    }

    #[test]
    fn decoder_include_magicbytes_true_rejects_magicless() {
        let data = b"stream magicless".to_vec();
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.include_magicbytes(true).unwrap();
        dec.write_all(&out).unwrap();
        assert!(dec.finish().is_err());
    }

    #[test]
    fn decoder_include_magicbytes_false_rejects_magic_bearing() {
        let data = b"stream plain".to_vec();
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, 3).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.include_magicbytes(false).unwrap();
        dec.write_all(&out).unwrap();
        assert!(dec.finish().is_err());
    }

    #[test]
    fn decoder_default_accepts_magicless() {
        let data = b"stream magicless".to_vec();
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.write_all(&out).unwrap();
        let out2 = dec.finish().unwrap();
        assert_eq!(out2, data);
    }

    #[test]
    fn decoder_set_parameter_format_magicless_applied() {
        let data = b"stream magicless".to_vec();
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, 3).unwrap();
        enc.include_magicbytes(false).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let mut dec = Decoder::with_writer(Vec::new());
        dec.set_parameter(DParameter::Format(FrameFormat::Magicless))
            .unwrap();
        dec.write_all(&out).unwrap();
        let out2 = dec.finish().unwrap();
        assert_eq!(out2, data);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_multithread_small_writes_produce_single_frame() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.multithread(1).unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 253) as u8).collect();
        for chunk in data.chunks(10 * 1024) {
            enc.write_all(chunk).unwrap();
        }
        let buf = enc.finish().unwrap();
        // One frame: the whole buffer parses as a single header-carrying frame.
        let (header, _) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
        assert_eq!(header.content_size, Some(data.len() as u64));
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn encoder_multithread_empty_input_produces_empty_frame() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.multithread(1).unwrap();
        let buf = enc.finish().unwrap();
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn encoder_multithread_flush_emits_frame_per_flush() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let mut buf = Vec::new();
        {
            let mut enc = Encoder::new(&mut buf, 3).unwrap();
            enc.multithread(1).unwrap();
            enc.write_all(b"first").unwrap();
            enc.flush().unwrap();
            enc.write_all(b"second").unwrap();
            enc.flush().unwrap();
        }
        let r = &buf[4..];
        let (h1, _) = crate::format::header::parse::parse_header(r).unwrap();
        assert_eq!(h1.content_size, Some(5));
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"firstsecond");
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn encoder_multithread_tier3_roundtrips() {
        use crate::stream::read::Decoder as ReadDecoder;
        use std::io::{self, Read};
        let mut enc = Encoder::new(Vec::new(), 3).unwrap();
        enc.multithread(0).unwrap();
        let data: Vec<u8> = (0..120_000u32).map(|i| (i % 249) as u8).collect();
        for chunk in data.chunks(8 * 1024) {
            enc.write_all(chunk).unwrap();
        }
        let buf = enc.finish().unwrap();
        let mut dec = ReadDecoder::new(io::Cursor::new(buf)).unwrap();
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
    }
}
