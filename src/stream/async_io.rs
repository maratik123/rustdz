//! Async (futures-io) wrappers — Phase 6.5 (docs/6.5-async-wrappers.md).
//!
//! [`AsyncEncoder`] mirrors the sync writer-side `Encoder` (`Write` impl) and
//! [`AsyncDecoder`] mirrors the sync reader-side `Decoder` (`Read` impl),
//! driven by `futures_io::AsyncWrite` / `futures_io::AsyncRead` instead of
//! `std::io` traits.
//!
//! Chunking strategy: input accumulates into a `job_size` (128 KiB) chunk;
//! each full chunk is compressed as a complete zstd frame and written to the
//! inner writer, so the output is a concatenation of valid frames (the zstd
//! format allows multiple concatenated frames). Each frame carries its own
//! header/blocks/epilogue, so there is no shared epilogue step on close — this
//! intentionally deviates from the single-frame sync layout.
//!
//! Only the entry points (`new`/`with_dictionary`/`into_inner`/`get_ref`/
//! `get_mut`/`recommended_input_size`/`single_frame`/`recommended_output_size`
//! and the I/O trait methods) are public; internals are private.
//!
//! Mirroring notes:
//! - sync `Encoder::finish(self) -> Result<W, Error>` is implemented as
//!   `finish(self) -> Result<(), Error>`: a `!Unpin` inner writer cannot be
//!   moved back out of a `Pin<Box<W>>` in safe code. The writer is available
//!   via `into_inner(self)` before finish.
//! - `AsyncEncoder` has no `auto_finish()` helper; the sync `AutoFinishEncoder`
//!   keeps a callback + panic-safe drop, which is not mirrored here.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_io::{AsyncRead, AsyncWrite};
use pin_project_lite::pin_project;

#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::SequentialExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;

use crate::cancel::CancelFlag;
use crate::compress::encode_frame_with_settings;
use crate::decompress::frame::decompress_all_with_dict;
use crate::dict::DictState;
use crate::error::Error;
use crate::parameters::Strategy;
use crate::stream::{content_size_for, frame_settings};

/// Suggested chunk size for dispatching jobs.
const JOB_SIZE: usize = 128 * 1024;

/// Scratch buffer size used by the eager async decoder.
const READ_CHUNK: usize = 16 * 1024;

#[cfg(feature = "parallel")]
type QueueType = RingBuffer;
#[cfg(not(feature = "parallel"))]
type QueueType = ();

pin_project! {
    /// Future driving [`AsyncEncoder::finish`] to completion.
    ///
    /// Awaiting it drains the remaining chunk, writes all dispatched frames and
    /// closes the inner writer. Yields `Poll::Pending` while a slot is
    /// IN_PROGRESS; once complete the encoder is dropped (writer dropped along
    /// with it).
    #[allow(clippy::type_complexity)]
    pub struct AsyncFinish<W> {
        #[pin]
        encoder: AsyncEncoder<W>,
    }
}

impl<W: AsyncWrite> Future for AsyncFinish<W> {
    type Output = Result<(), Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let p = self.project();
        match p.encoder.poll_close(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(e)) => Poll::Ready(Err(Error::from(e))),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "frame-header option flags are kept transposed for flat projection; sub-struct would gain an extra level for every access"
)]
struct EncoderState {
    level: i32,
    checksum: bool,
    window_log: u32,
    magicbytes: bool,
    pledged_src_size: Option<u64>,
    include_contentsize: bool,
    include_dictid: bool,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<u32>,
    strategy: Option<Strategy>,
    dictionary: Option<DictState<'static>>,
    finished: bool,
    /// Input bytes buffered but not yet dispatched.
    buffered: Vec<u8>,
    /// Slot indices already dispatched (oldest first).
    #[cfg(feature = "parallel")]
    dispatched: Vec<usize>,
    /// Output bytes taken from a completed slot and still being written to inner W.
    output_pending: Vec<u8>,
    /// Slot index whose data `output_pending` came from (released once drained).
    out_slot: Option<usize>,
}

impl EncoderState {
    fn new(level: i32, dictionary: Option<Vec<u8>>) -> Self {
        Self {
            level,
            checksum: false,
            window_log: 0,
            magicbytes: true,
            pledged_src_size: None,
            include_contentsize: true,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            dictionary: dictionary.map(DictState::RawOwned),
            finished: false,
            buffered: Vec::new(),
            #[cfg(feature = "parallel")]
            dispatched: Vec::new(),
            output_pending: Vec::new(),
            out_slot: None,
        }
    }

    const fn content_size(&self, len: usize) -> Option<u64> {
        content_size_for(self.include_contentsize, self.pledged_src_size, len)
    }

    fn frame_settings(&self, len: usize) -> crate::compress::FrameSettings<'static> {
        frame_settings(
            self.magicbytes,
            self.content_size(len),
            self.dictionary.clone(),
            self.include_dictid,
            self.enable_ldm,
            self.target_cblock_size,
            self.strategy,
        )
    }
}

pin_project! {
    /// Async writer-side encoder.
    pub struct AsyncEncoder<W> {
        #[pin]
        inner: W,
        state: EncoderState,
        cancel: Arc<CancelFlag>,
        queue: QueueType,
    }
}

impl<W: AsyncWrite> AsyncEncoder<W> {
    /// Creates a new async encoder.
    ///
    /// `level`: compression level (1-22). A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an error if the writer is not a writable async writer.
    pub fn new(writer: W, level: i32) -> Result<Self, Error> {
        Self::with_dictionary(writer, level, &[])
    }

    /// Creates a new async encoder, using an existing dictionary.
    ///
    /// The dictionary is owned by the encoder (cloned into `'static`).
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary is invalid.
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> Result<Self, Error> {
        Ok(Self::build(
            writer,
            level,
            Some(dictionary.to_vec()),
            Arc::new(CancelFlag::new()),
            None,
        ))
    }

    /// Creates a new async encoder with a caller-provided cancellation flag.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer is not a writable async writer.
    pub fn with_cancel_flag(writer: W, flag: Arc<CancelFlag>) -> Result<Self, Error> {
        Ok(Self::build(writer, 0, None, flag, None))
    }

    /// Creates a new async encoder with a caller-provided executor.
    ///
    /// Requires the `parallel` feature.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer is not a writable async writer.
    #[cfg(feature = "parallel")]
    pub fn with_executor(
        writer: W,
        executor: Arc<dyn crate::parallel::BlockExecutor>,
    ) -> Result<Self, Error> {
        Ok(Self::build(
            writer,
            0,
            None,
            Arc::new(CancelFlag::new()),
            Some(executor),
        ))
    }

    /// Creates a new async encoder using the Rayon thread pool.
    ///
    /// Requires the `rayon` feature.
    ///
    /// # Errors
    ///
    /// Returns an error if the writer is not a writable async writer.
    #[cfg(feature = "rayon")]
    pub fn with_rayon(writer: W) -> Result<Self, Error> {
        Ok(Self::build(
            writer,
            0,
            None,
            Arc::new(CancelFlag::new()),
            Some(Arc::new(RayonExecutor)),
        ))
    }

    #[cfg(feature = "parallel")]
    fn build(
        writer: W,
        level: i32,
        dictionary: Option<Vec<u8>>,
        cancel: Arc<CancelFlag>,
        executor: Option<Arc<dyn crate::parallel::BlockExecutor>>,
    ) -> Self {
        let executor = executor.unwrap_or_else(|| Arc::new(SequentialExecutor));
        let queue = RingBuffer::with_cancel_flag(executor, Arc::clone(&cancel));
        Self {
            inner: writer,
            state: EncoderState::new(level, dictionary),
            cancel,
            queue,
        }
    }

    #[cfg(not(feature = "parallel"))]
    fn build(
        writer: W,
        level: i32,
        dictionary: Option<Vec<u8>>,
        cancel: Arc<CancelFlag>,
        _executor: Option<()>,
    ) -> Self {
        Self {
            inner: writer,
            state: EncoderState::new(level, dictionary),
            cancel,
            queue: (),
        }
    }

    /// Sets the internal cancellation flag without dropping the encoder.
    ///
    /// The writer should stop accepting new data; pending jobs are cancelled.
    pub fn cancel(&self) {
        self.cancel.store_cancelled();
    }

    /// Sets the expected size of the input.
    ///
    /// Recorded in the frame header (when contentsize is enabled).
    ///
    /// # Errors
    ///
    /// Returns an error if the pledged size cannot be recorded.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) -> Result<(), Error> {
        self.state.pledged_src_size = size;
        Ok(())
    }

    /// Enables or disables storing of the contentsize in the header.
    ///
    /// # Errors
    ///
    /// Returns an error if the content-size option cannot be recorded.
    pub const fn include_contentsize(&mut self, include_contentsize: bool) -> Result<(), Error> {
        self.state.include_contentsize = include_contentsize;
        Ok(())
    }

    /// Returns a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        JOB_SIZE
    }

    /// Acquires a reference to the underlying writer.
    #[must_use]
    pub const fn get_ref(&self) -> &W {
        &self.inner
    }

    /// Acquires a mutable reference to the underlying writer.
    #[must_use]
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// Returns the inner writer without consuming the stream.
    pub fn into_inner(self) -> W {
        let Self { inner, .. } = self;
        inner
    }

    /// Finishes the stream: dispatches the remaining chunk, drains all pending
    /// jobs and closes the inner writer.
    ///
    /// # Errors
    ///
    /// Returns an error if the final write fails, the operation was cancelled,
    /// or the encoder is already finished.
    pub const fn finish(self) -> AsyncFinish<W> {
        AsyncFinish { encoder: self }
    }
}

/// Writes the pending output bytes taken earlier into the inner writer.
fn drain_pending<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    if state.output_pending.is_empty() {
        return Poll::Ready(Ok(()));
    }
    let mut inner = inner;
    let mut off = 0usize;
    loop {
        let remaining = &state.output_pending[off..];
        match inner.as_mut().poll_write(cx, remaining) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(0)) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "writer returned zero bytes",
                )));
            }
            Poll::Ready(Ok(n)) => {
                off += n;
                if state.output_pending.len() == off {
                    state.output_pending.clear();
                    if let Some(idx) = state.out_slot.take() {
                        release_slot(queue, idx, state);
                    }
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }
}

/// Drains all ready slots (oldest first) into the inner writer. Returns
/// `Poll::Ready(Ok(()))` when every dispatched slot is either fully written or
/// still `IN_PROGRESS`, `Poll::Pending` when the inner writer wants to wait.
#[cfg(feature = "parallel")]
fn drain_ready_slots<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &RingBuffer,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    let mut inner = inner;
    loop {
        let Some(&idx) = state.dispatched.first() else {
            return Poll::Ready(Ok(()));
        };
        let result = queue.poll_ready(idx, cx);
        match result {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
            Poll::Ready(Ok(chunk)) => {
                let mut off = 0usize;
                let mut remaining = &chunk[..];
                loop {
                    if remaining.is_empty() {
                        break;
                    }
                    match inner.as_mut().poll_write(cx, remaining) {
                        Poll::Pending => {
                            state.dispatched.retain(|i| *i != idx);
                            state.output_pending = chunk[off..].to_vec();
                            state.out_slot = Some(idx);
                            return Poll::Pending;
                        }
                        Poll::Ready(Err(e)) => {
                            release_slot(queue, idx, state);
                            return Poll::Ready(Err(e));
                        }
                        Poll::Ready(Ok(0)) => {
                            release_slot(queue, idx, state);
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::WriteZero,
                                "writer returned zero bytes",
                            )));
                        }
                        Poll::Ready(Ok(n)) => {
                            off += n;
                            remaining = &chunk[off..];
                        }
                    }
                }
                release_slot(queue, idx, state);
                state.out_slot = None;
            }
        }
    }
}

/// Dispatches the currently buffered chunk through the queue (parallel path).
#[cfg(feature = "parallel")]
fn dispatch_chunk(
    queue: &RingBuffer,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    idx: usize,
) {
    let chunk = std::mem::take(&mut state.buffered);
    let settings = state.frame_settings(chunk.len());
    let checksum = state.checksum;
    let level = state.level;
    let window_log = state.window_log;
    let cancel = Arc::clone(cancel);
    queue.dispatch(idx, move || {
        encode_frame_with_settings(&chunk, checksum, level, window_log, &settings, &cancel)
    });
    state.dispatched.push(idx);
}

/// Encodes the buffered chunk synchronously (single-thread path) and stores the
/// frame bytes into `output_pending`.
#[cfg(not(feature = "parallel"))]
fn encoding_chunk_sync(cancel: &CancelFlag, state: &mut EncoderState) -> io::Result<()> {
    let chunk = std::mem::take(&mut state.buffered);
    let settings = state.frame_settings(chunk.len());
    match encode_frame_with_settings(
        &chunk,
        state.checksum,
        state.level,
        state.window_log,
        &settings,
        cancel,
    ) {
        Ok(bytes) => {
            state.output_pending = bytes;
            Ok(())
        }
        Err(e) => {
            state.buffered = chunk;
            Err(Error::from(e).into())
        }
    }
}

#[cfg(feature = "parallel")]
fn release_slot(queue: &RingBuffer, idx: usize, state: &mut EncoderState) {
    queue.release_slot(idx);
    state.dispatched.retain(|i| *i != idx);
}

#[cfg(not(feature = "parallel"))]
fn release_slot(_queue: &(), _idx: usize, _state: &mut EncoderState) {}

impl<W: AsyncWrite> AsyncWrite for AsyncEncoder<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut p = self.project();
        let state = &mut *p.state;

        // Phase 1: drain output bytes taken earlier.
        match drain_pending(p.inner.as_mut(), state, p.queue, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        }

        // Phase 3: accumulate buf into the current chunk.
        let mut consumed = 0usize;
        let mut buf = buf;
        loop {
            let room = JOB_SIZE - state.buffered.len();
            if buf.len() <= room {
                state.buffered.extend_from_slice(buf);
                consumed += buf.len();
                return Poll::Ready(Ok(consumed));
            }
            // buf.len() > room: fill the remaining room bytes and dispatch the
            // full chunk. Before absorbing any bytes, secure a dispatch slot.
            // Drain previously dispatched output first so it is not overwritten.
            match drain_pending(p.inner.as_mut(), state, p.queue, cx) {
                Poll::Pending => {
                    if consumed == 0 {
                        return Poll::Pending;
                    }
                    return Poll::Ready(Ok(consumed));
                }
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            }
            #[cfg(feature = "parallel")]
            {
                let idx = match p.queue.poll_free_slot(cx) {
                    Poll::Ready(i) => Some(i),
                    Poll::Pending => {
                        match drain_ready_slots(p.inner.as_mut(), state, p.queue, cx) {
                            Poll::Ready(Ok(())) => match p.queue.poll_free_slot(cx) {
                                Poll::Ready(i) => Some(i),
                                Poll::Pending => None,
                            },
                            Poll::Pending => None,
                            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                        }
                    }
                };
                let Some(idx) = idx else {
                    if consumed == 0 {
                        return Poll::Pending;
                    }
                    return Poll::Ready(Ok(consumed));
                };
                state.buffered.extend_from_slice(&buf[..room]);
                consumed += room;
                buf = &buf[room..];
                dispatch_chunk(p.queue, p.cancel, state, idx);
            }
            #[cfg(not(feature = "parallel"))]
            {
                state.buffered.extend_from_slice(&buf[..room]);
                consumed += room;
                buf = &buf[room..];
                if let Err(e) = encoding_chunk_sync(&p.cancel, state) {
                    return Poll::Ready(Err(e));
                }
            }
            if buf.is_empty() {
                return Poll::Ready(Ok(consumed));
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut p = self.project();
        match drain_pending(p.inner.as_mut(), &mut *p.state, p.queue, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        }
        p.inner.as_mut().poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut p = self.project();
        let state = &mut *p.state;
        if state.finished {
            return Poll::Ready(Ok(()));
        }
        // Drain any previously dispatched output before dispatching the
        // remaining chunk, so it is not overwritten.
        match drain_pending(p.inner.as_mut(), state, p.queue, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        }
        // Dispatch the remaining buffered bytes as the final chunk.
        #[cfg(feature = "parallel")]
        if !state.buffered.is_empty() {
            let idx = match p.queue.poll_free_slot(cx) {
                Poll::Ready(i) => i,
                Poll::Pending => match drain_ready_slots(p.inner.as_mut(), state, p.queue, cx) {
                    Poll::Ready(Ok(())) => match p.queue.poll_free_slot(cx) {
                        Poll::Ready(i) => i,
                        Poll::Pending => return Poll::Pending,
                    },
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                },
            };
            dispatch_chunk(p.queue, p.cancel, state, idx);
        }
        #[cfg(not(feature = "parallel"))]
        if !state.buffered.is_empty() {
            if let Err(e) = encoding_chunk_sync(&p.cancel, state) {
                return Poll::Ready(Err(e));
            }
        }
        // Write output bytes taken earlier.
        match drain_pending(p.inner.as_mut(), state, p.queue, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        }
        // Drain all dispatched slots.
        #[cfg(feature = "parallel")]
        match drain_ready_slots(p.inner.as_mut(), state, p.queue, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {}
        }
        state.finished = true;
        p.inner.as_mut().poll_close(cx)
    }
}

pin_project! {
    /// Async reader-side decoder.
    pub struct AsyncDecoder<R> {
        #[pin]
        inner: R,
        state: DecoderState,
    }
}

pin_project! {
    /// Future driving [`AsyncDecoder::finish`] to completion.
    ///
    /// Awaiting it drains the remaining input and discards the decoder.
    /// Yields `Poll::Pending` while the inner reader wants more data.
    pub struct DecoderFinish<R> {
        #[pin]
        encoder: AsyncDecoder<R>,
    }
}

impl<R: AsyncRead> Future for DecoderFinish<R> {
    type Output = Result<(), Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let p = self.project();
        let mut buf = [0u8; READ_CHUNK];
        match p.encoder.poll_read(cx, &mut buf) {
            Poll::Ready(Ok(0) | Err(_)) => Poll::Ready(Ok(())),
            Poll::Ready(Ok(_)) | Poll::Pending => Poll::Pending,
        }
    }
}

struct DecoderState {
    dictionary: Option<DictState<'static>>,
    single_frame: bool,
    input: Vec<u8>,
    decoded: Option<Vec<u8>>,
    pos: usize,
    window_log_max: Option<u32>,
    magicbytes: Option<bool>,
}

impl<R: AsyncRead> AsyncDecoder<R> {
    /// Creates a new async decoder.
    ///
    /// Construction does not read from or consume the reader. Decoding happens
    /// lazily on the first read: the whole input is buffered and decompressed,
    /// then served from the output buffer (eager read-all, mirroring the sync decoder).
    ///
    /// # Errors
    ///
    /// Returns an error if the reader is not a readable async reader.
    pub fn new(reader: R) -> Result<Self, Error> {
        Ok(Self {
            inner: reader,
            state: DecoderState::new(None),
        })
    }

    /// Creates a new async decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, Error> {
        crate::dict::EncoderDictionary::try_new(dictionary, 0)?;
        Ok(Self {
            inner: reader,
            state: DecoderState::new(Some(dictionary.to_vec())),
        })
    }

    /// Sets this `AsyncDecoder` to stop after the first frame.
    ///
    /// By default, it keeps concatenating frames until EOF is reached.
    #[must_use]
    pub const fn single_frame(mut self) -> Self {
        self.state.single_frame = true;
        self
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        READ_CHUNK
    }

    /// Acquires a reference to the underlying reader.
    #[must_use]
    pub const fn get_ref(&self) -> &R {
        &self.inner
    }

    /// Acquires a mutable reference to the underlying reader.
    #[must_use]
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Returns the inner reader without consuming additional input.
    pub fn into_inner(self) -> R {
        let Self { inner, .. } = self;
        inner
    }

    /// Reads the remaining input and closes the decoder.
    ///
    /// Errors during the final drain are ignored (mirrors the sync decoder's
    /// `finish`).
    pub const fn finish(self) -> DecoderFinish<R> {
        DecoderFinish { encoder: self }
    }
}

impl DecoderState {
    fn new(dictionary: Option<Vec<u8>>) -> Self {
        Self {
            dictionary: dictionary.map(DictState::RawOwned),
            single_frame: false,
            input: Vec::new(),
            decoded: None,
            pos: 0,
            window_log_max: None,
            magicbytes: None,
        }
    }
}

impl<R: AsyncRead> AsyncRead for AsyncDecoder<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut p = self.project();
        let state = &mut *p.state;
        if state.decoded.is_none() {
            loop {
                let inner = p.inner.as_mut();
                let mut tmp = [0u8; READ_CHUNK];
                match inner.poll_read(cx, &mut tmp) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Ready(Ok(0)) => break,
                    Poll::Ready(Ok(n)) => state.input.extend_from_slice(&tmp[..n]),
                }
            }
            let out = decompress_all_with_dict(
                &state.input,
                state.single_frame,
                state.dictionary.as_ref(),
                state.window_log_max,
                state.magicbytes,
                CancelFlag::NEVER,
            )
            .map_err(io::Error::from);
            match out {
                Ok(out) => {
                    state.decoded = Some(out);
                    state.input.clear();
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
            state.pos = 0;
        }
        let Some(out) = state.decoded.as_ref() else {
            return Poll::Ready(Ok(0));
        };
        let out_len = out.len();
        if state.pos >= out_len {
            return Poll::Ready(Ok(0));
        }
        let n = buf.len().min(out_len - state.pos);
        buf[..n].copy_from_slice(&out[state.pos..state.pos + n]);
        state.pos += n;
        Poll::Ready(Ok(n))
    }
}
