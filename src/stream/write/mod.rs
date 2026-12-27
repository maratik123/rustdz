//! Write-based `Write` interfaces for compressing and decompressing.

#[cfg(feature = "parallel")]
use crate::cancel::CancelFlag;
use crate::cancel::NeverCancelled;
#[cfg(not(feature = "parallel"))]
use crate::compress::{FrameCoreInput, dict_content_size, encode_frame_into_out};
use crate::dict::{DecoderDictionary, DictState, EncoderDictionary};
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::{BlockExecutor, SequentialExecutor};
use crate::parameters::{DParameter, validate_level};
#[cfg(feature = "parallel")]
use crate::stream::check_pledged_size;
#[cfg(feature = "parallel")]
use crate::stream::sync_parallel::{self, JOB_SIZE, ParallelState};
#[cfg(not(feature = "parallel"))]
use crate::stream::{FrameSettingsInput, check_pledged_size, make_frame_settings};
#[cfg(not(feature = "parallel"))]
use crate::workspace::CompressWorkspace;
use crate::workspace::DecompressWorkspace;
use std::borrow::Cow;
use std::fmt;
use std::io::{self, Write};
use std::num::NonZeroU8;
use std::num::NonZeroU32;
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

/// Error returned by [`Encoder::try_finish`] on failure.
///
/// Carries the unfinished `Encoder<W>` (wrapped in a box) and the underlying
/// [`Error`] so the caller can retry after fixing the underlying writer, e.g.
/// to resume a failed write. Boxing the tuple keeps the error variant small,
/// matching the `std::io::IntoInnerError` pattern.
pub struct FinishError<'a, W> {
    inner: Box<(Encoder<'a, W>, Error)>,
}

impl<'a, W> FinishError<'a, W> {
    /// Unwraps the error and returns the unfinished encoder plus the error.
    #[must_use]
    pub fn into_parts(self) -> (Encoder<'a, W>, Error) {
        *self.inner
    }

    /// Returns the underlying error.
    #[must_use]
    pub fn error(&self) -> &Error {
        &self.inner.1
    }
}

impl<W> fmt::Display for FinishError<'_, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(f)
    }
}

impl<W> fmt::Debug for FinishError<'_, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FinishError")
            .field("error", self.error())
            .finish()
    }
}

impl<W: Send + fmt::Debug> std::error::Error for FinishError<'_, W> {}

impl<'a, W> From<FinishError<'a, W>> for Error {
    fn from(fe: FinishError<'a, W>) -> Self {
        fe.into_parts().1
    }
}

/// A writer-side encoder.
pub struct Encoder<'a, W> {
    writer: W,
    level: i32,
    #[cfg(not(feature = "parallel"))]
    buffer: Vec<u8>,
    dictionary: Option<DictState<'a>>,
    toggles: FrameToggles,
    window_log: Option<NonZeroU8>,
    pledged_src_size: Option<u64>,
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
    finished: bool,
    #[cfg(not(feature = "parallel"))]
    workspace: CompressWorkspace,
    #[cfg(not(feature = "parallel"))]
    blocks: Vec<u8>,
    #[cfg(not(feature = "parallel"))]
    pending: Vec<u8>,
    #[cfg(not(feature = "parallel"))]
    pending_offset: usize,
    #[cfg(feature = "parallel")]
    parallel: Option<ParallelState>,
    #[cfg(feature = "parallel")]
    custom_executor: Option<Arc<dyn BlockExecutor>>,
    nb_workers: Option<NonZeroU32>,
}

/// Shared constructor state for `Encoder`: all fields that do not require
/// runtime allocation, with the given `level` and `dictionary`.
fn encoder_base<W: Write>(
    writer: W,
    level: i32,
    dictionary: Option<DictState<'_>>,
) -> Encoder<'_, W> {
    Encoder {
        writer,
        level,
        #[cfg(not(feature = "parallel"))]
        buffer: Vec::new(),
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
        finished: false,
        #[cfg(not(feature = "parallel"))]
        workspace: CompressWorkspace::new(),
        #[cfg(not(feature = "parallel"))]
        blocks: Vec::new(),
        #[cfg(not(feature = "parallel"))]
        pending: Vec::new(),
        #[cfg(not(feature = "parallel"))]
        pending_offset: 0,
        #[cfg(feature = "parallel")]
        parallel: None,
        #[cfg(feature = "parallel")]
        custom_executor: None,
        nb_workers: None,
    }
}

#[cfg(not(feature = "parallel"))]
fn reserved_buffer() -> Result<Vec<u8>, Error> {
    let mut buffer: Vec<u8> = Vec::new();
    buffer
        .try_reserve_exact(RESERVED_BUFFER_SIZE)
        .map_err(Error::OutOfMemory)?;
    Ok(buffer)
}

/// Shared constructor state for `Decoder`: all fields that do not require
/// runtime allocation, with the given `writer` and `dictionary`.
const fn decoder_base<W: Write>(writer: W, dictionary: Option<DictState<'_>>) -> Decoder<'_, W> {
    Decoder {
        writer,
        dictionary,
        input: Vec::new(),
        workspace: DecompressWorkspace::new(),
        out: Vec::new(),
        finished: false,
        window_log_max: None,
        magicbytes: None,
        pledged_src_size: None,
    }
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
    workspace: DecompressWorkspace,
    out: Vec<u8>,
    finished: bool,
    window_log_max: Option<NonZeroU8>,
    magicbytes: Option<bool>,
    pledged_src_size: Option<u64>,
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
                Some(DictState::Raw(Cow::Owned(dictionary.to_vec()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(dictionary.to_owned()))),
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
                Some(DictState::Raw(Cow::Owned(prefix.as_ref().to_vec()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(prefix.as_ref().to_owned()))),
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
    let mut encoder = encoder_base(writer, level, dictionary);
    encoder.buffer = reserved_buffer()?;
    Ok(encoder)
}

#[cfg(feature = "parallel")]
fn new_state<W: Write>(writer: W, level: i32, dictionary: Option<DictState<'_>>) -> Encoder<'_, W> {
    let dictionary_bytes = sync_parallel::dict_bytes_and_id(dictionary.clone());
    let mut encoder = encoder_base(writer, level, dictionary);
    encoder.parallel = Some(ParallelState::new(
        Arc::new(SequentialExecutor),
        Arc::default(),
        dictionary_bytes,
    ));
    encoder
}

impl<'a, W: Write> Encoder<'a, W> {
    /// Creates a new encoder from a prepared writer.
    pub fn with_writer(writer: W) -> Self {
        encoder_base(writer, 0, None)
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
                Some(DictState::Raw(Cow::Owned(ref_prefix.to_owned()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(ref_prefix.to_owned()))),
            )
        }
    }

    /// Creates a new encoder with a caller-provided executor.
    ///
    /// Requires the `parallel` feature. Output is dispatched as chunked frames
    /// through the shared ring-buffer queue (an executor that returns inline
    /// is the fast path).
    ///
    #[cfg(feature = "parallel")]
    pub fn with_executor(writer: W, executor: Arc<dyn BlockExecutor>) -> Self {
        let custom = Some(Arc::clone(&executor));
        let mut encoder = Self::build_parallel(writer, 0, None, Some(executor), &Arc::default());
        encoder.custom_executor = custom;
        encoder
    }

    /// Creates a new encoder using the Rayon thread pool.
    ///
    /// Requires the `rayon` feature.
    #[cfg(feature = "rayon")]
    pub fn with_rayon(writer: W) -> Self {
        Self::build_parallel(
            writer,
            0,
            None,
            Some(Arc::new(RayonExecutor)),
            &Arc::default(),
        )
    }

    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// The wrapper finishes the stream (and invokes `finish()`) when it is dropped.
    #[cfg(feature = "parallel")]
    fn build_parallel(
        writer: W,
        level: i32,
        dictionary: Option<(Arc<[u8]>, Option<NonZeroU32>)>,
        executor: Option<Arc<dyn BlockExecutor>>,
        cancel: &Arc<CancelFlag>,
    ) -> Self {
        let executor = executor.unwrap_or_else(|| Arc::new(SequentialExecutor));
        let parallel = ParallelState::new(executor, Arc::clone(cancel), dictionary);
        let mut encoder = encoder_base(writer, level, None);
        encoder.parallel = Some(parallel);
        encoder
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
        self.try_finish().map_err(Error::from)
    }

    /// **Required**: Attempts to finish the stream.
    ///
    /// You *need* to finish the stream when you're done writing, either with
    /// this method or with [`finish(self)`](#method.finish).
    ///
    /// This returns the inner writer if the finish was successful, or a
    /// [`FinishError`] carrying the unfinished encoder plus the error if it
    /// wasn't.
    ///
    /// Do not write more data after calling `try_finish`, even if it failed:
    /// call it again instead. Once the end of the frame is being written,
    /// `write` returns an error.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated,
    /// or an error from the underlying writer.
    pub fn try_finish(mut self) -> Result<W, FinishError<'a, W>> {
        match self.do_finish() {
            Ok(()) => {
                let Encoder { writer, .. } = self;
                Ok(writer)
            }
            Err(e) => Err(FinishError {
                inner: Box::new((self, e)),
            }),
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
        {
            if self.finished {
                return Ok(());
            }
            self.flush()?;
            self.finished = true;
            Ok(())
        }
    }

    #[cfg(feature = "parallel")]
    fn ensure_parallel_initialized(&mut self) {
        if self.parallel.is_none() {
            let bytes = sync_parallel::dict_bytes_and_id(self.dictionary.clone());
            self.parallel = Some(ParallelState::new(
                Arc::new(SequentialExecutor),
                Arc::default(),
                bytes,
            ));
        }
    }

    #[cfg(feature = "parallel")]
    fn do_finish_parallel(&mut self) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        self.ensure_parallel_initialized();
        self.emit_final_frame()?;
        self.finished = true;
        Ok(())
    }

    /// Emits the final frame: retries a pending failed write, encodes via the
    /// MT path when configured, or dispatches the final chunk through the
    /// queue and drains it, restoring the source bytes on failure.
    #[cfg(feature = "parallel")]
    fn emit_final_frame(&mut self) -> Result<(), Error> {
        {
            let Some(state) = self.parallel.as_mut() else {
                return Err(Error::InvalidState);
            };
            // Retry of an earlier failed write: resume from the kept offset.
            if let Some((ref frame, mut offset)) = state.pending_frame {
                let frame = frame.clone();
                match crate::stream::write_frame(&mut self.writer, &frame, &mut offset) {
                    Ok(()) => {
                        state.pending_frame = None;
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
                let cancel = state.cancel.clone();
                let opts = crate::compress::mt::mt_opts_from_encoder(self)?;
                let frame = match crate::compress::mt::mt_encode(
                    &chunk,
                    &opts,
                    n_workers.get(),
                    self.custom_executor.as_ref(),
                    &cancel,
                ) {
                    Ok(frame) => frame,
                    Err(e) => {
                        if let Some(state) = self.parallel.as_mut() {
                            state.buffered = chunk;
                        }
                        return Err(e);
                    }
                };
                let mut offset = 0usize;
                return match crate::stream::write_frame(&mut self.writer, &frame, &mut offset) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        if let Some(state) = self.parallel.as_mut() {
                            state.pending_frame = Some((frame, offset));
                        }
                        Err(Error::from(e))
                    }
                };
            }
        }
        // Encode the final chunk even when empty, so an empty stream still
        // emits a (possibly empty) frame.
        self.dispatch_buffered_chunk()
    }

    /// Takes the buffered input, builds the shared frame settings, dispatches
    /// the chunk and drains the queue into `writer`. On cancellation the source
    /// bytes are restored and `Error::Cancelled` is returned; on dispatch/drain
    /// failure the chunk is restored when no pending frame was kept (worker
    /// failure) and the error is returned as [`Error::from`].
    #[cfg(feature = "parallel")]
    fn dispatch_buffered_chunk(&mut self) -> Result<(), Error> {
        let Some(state) = self.parallel.as_mut() else {
            return Err(Error::InvalidState);
        };
        let chunk = std::mem::take(&mut state.buffered);
        let chunk_arc: Arc<[u8]> = Arc::from(chunk);
        let input = sync_parallel::DispatchInput {
            chunk: chunk_arc.clone(),
            toggles: self.toggles,
            pledged: self.pledged_src_size,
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
            dictionary: state.dictionary_bytes.clone(),
            checksum: self.toggles.checksum,
            level: self.level,
            window_log: self.window_log,
        };
        let result = sync_parallel::dispatch_and_drain(
            &state.queue,
            &state.cancel,
            input,
            &mut state.dispatched,
            &mut state.pending_frame,
            &mut self.writer,
        );
        let result = match result {
            Err(input) => {
                state.buffered = input.chunk.to_vec();
                return Err(Error::Cancelled);
            }
            Ok(r) => r,
        };
        if let Err(e) = result {
            if state.pending_frame.is_none() {
                // Worker failed to encode: the chunk was never encoded,
                // so restore the source bytes.
                state.buffered = chunk_arc.to_vec();
            }
            return Err(Error::from(e));
        }
        Ok(())
    }

    /// Emits a frame for `flush`: retries a pending failed write, encodes via
    /// the MT path when configured, or dispatches the final chunk through the
    /// queue and drains it — identical to the finish path, minus the finished
    /// flag (a flush does not terminate the stream).
    #[cfg(feature = "parallel")]
    fn flush_parallel(&mut self) -> io::Result<()> {
        self.ensure_parallel_initialized();
        self.emit_final_frame().map_err(io::Error::from)
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
    }

    crate::stream::encoder_set_parameter_method!();

    crate::stream::encoder_toggle_methods!();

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
        self.nb_workers = match n_workers {
            None => None,
            Some(0) => Some(crate::compress::mt::resolve_worker_count()),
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
            self.pending =
                crate::compress::mt::mt_encode(data, &opts, n_workers.get(), NeverCancelled)?;
            Ok(())
        } else {
            let settings = make_frame_settings(FrameSettingsInput {
                toggles: self.toggles,
                pledged: self.pledged_src_size,
                len: data.len(),
                dictionary: self
                    .dictionary
                    .as_ref()
                    .map(crate::stream::logical_dictionary_state),
                enable_ldm: self.enable_ldm,
                target_cblock_size: self.target_cblock_size,
                strategy: self.strategy,
                overrides: crate::compress::params::ParamOverrides {
                    hash_log: self.hash_log,
                    chain_log: self.chain_log,
                    search_log: self.search_log,
                    min_match: self.min_match,
                    target_length: self.target_length,
                    ldm_hash_log: self.ldm_hash_log,
                    ldm_bucket_size_log: self.ldm_bucket_size_log,
                    ldm_min_match: self.ldm_min_match,
                    ldm_hash_rate_log: self.ldm_hash_rate_log,
                },
            });
            encode_frame_into_out(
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
                &mut self.workspace,
                &mut self.blocks,
                &mut self.pending,
            )
        }
    }

    #[cfg(not(feature = "parallel"))]
    fn flush_serial(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            let data = std::mem::take(&mut self.buffer);
            check_pledged_size(self.pledged_src_size, data.len()).map_err(io::Error::from)?;
            if let Err(e) = self.encode_final_chunk(&data) {
                self.pending.clear();
                self.buffer = data;
                return Err(io::Error::from(e));
            }
            self.pending_offset = 0;
        }
        crate::stream::write_frame(&mut self.writer, &self.pending, &mut self.pending_offset)?;
        self.pending.clear();
        self.pending_offset = 0;
        Ok(())
    }
}

impl<W: Write> Decoder<'static, W> {
    /// Creates a new decoder.
    pub const fn new(writer: W) -> Self {
        decoder_base(writer, None)
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(writer: W, dictionary: &[u8]) -> Result<Self, Error> {
        DecoderDictionary::try_copy(dictionary)?;
        Ok(decoder_base(
            writer,
            Some(DictState::Raw(Cow::Owned(dictionary.to_owned()))),
        ))
    }
}

impl<'a, W: Write> Decoder<'a, W> {
    /// Creates a new decoder around the given prepared writer.
    pub const fn with_writer(writer: W) -> Self {
        decoder_base(writer, None)
    }

    /// Creates a new decoder, using an existing prepared `DecoderDictionary`.
    ///
    pub const fn with_prepared_dictionary<'b>(
        writer: W,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> Self
    where
        'b: 'a,
    {
        decoder_base(writer, Some(DictState::DecoderPrepared(dictionary)))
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
        if self.finished {
            return Ok(());
        }
        self.flush()?;
        self.finished = true;
        Ok(())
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
        crate::stream::apply_dparam_to(&mut self.window_log_max, &mut self.magicbytes, parameter)
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is validated at flush/finish time: a decompressed
    /// size that differs from the pledged size errors.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) {
        self.pledged_src_size = size;
    }

    crate::stream::encoder_window_log_max_method!();

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// `true` requires the frame's magic header; `false` expects a magicless
    /// frame (magic-bearing input is rejected). By default, (neither set) both
    /// are accepted.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) {
        self.magicbytes = Some(include_magicbytes);
    }
}

impl<W: Write> Write for Encoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(feature = "parallel")]
        {
            if self.finished {
                return Err(Error::InvalidState.into());
            }
            self.ensure_parallel_initialized();
            {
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
            }
            let mut consumed = 0usize;
            let mut buf = buf;
            while !buf.is_empty() {
                {
                    let Some(state) = self.parallel.as_mut() else {
                        return Err(io::Error::other("encoder internal state missing"));
                    };
                    let room = JOB_SIZE - state.buffered.len();
                    if buf.len() <= room {
                        state.buffered.extend_from_slice(buf);
                        consumed += buf.len();
                        return Ok(consumed);
                    }
                    state.buffered.extend_from_slice(&buf[..room]);
                    consumed += room;
                    buf = &buf[room..];
                }
                self.dispatch_buffered_chunk()?;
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

    fn flush(&mut self) -> io::Result<()> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        #[cfg(feature = "parallel")]
        {
            self.flush_parallel()
        }
        #[cfg(not(feature = "parallel"))]
        {
            self.flush_serial()
        }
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
        self.workspace.clear();
        self.out.clear();
        crate::decompress::frame::decompress_all_with_dict_into_workspace(
            crate::decompress::frame::DecoderPipeline {
                data: &self.input,
                single_frame: false,
                dict: self.dictionary.as_ref(),
                window_log_max: self.window_log_max,
                magicbytes: self.magicbytes,
                cancel: NeverCancelled,
            },
            &mut self.workspace,
            &mut self.out,
        )
        .map_err(io::Error::from)?;
        if let Some(pledged) = self.pledged_src_size
            && pledged != self.out.len() as u64
        {
            return Err(
                Error::InvalidArgument("pledged size does not match decompressed size").into(),
            );
        }
        self.writer.write_all(&self.out)?;
        self.writer.flush()?;
        self.input.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests;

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
}
