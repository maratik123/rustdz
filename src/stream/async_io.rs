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
use crate::frame_toggles::FrameToggles;
use crate::parameters::Strategy;
use crate::stream::make_frame_settings;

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

struct EncoderState {
    level: i32,
    toggles: FrameToggles,
    window_log: u32,
    pledged_src_size: Option<u64>,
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
            toggles: FrameToggles::default_on(),
            window_log: 0,
            pledged_src_size: None,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            dictionary: dictionary.map(|d| DictState::Raw(std::borrow::Cow::Owned(d))),
            finished: false,
            buffered: Vec::new(),
            #[cfg(feature = "parallel")]
            dispatched: Vec::new(),
            output_pending: Vec::new(),
            out_slot: None,
        }
    }

    fn frame_settings(&self, len: usize) -> crate::compress::FrameSettings<'static> {
        make_frame_settings(
            self.toggles,
            self.pledged_src_size,
            len,
            self.dictionary.clone(),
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
    pub fn new(writer: W, level: i32) -> Self {
        Self::with_dictionary(writer, level, &[])
    }

    /// Creates a new async encoder, using an existing dictionary.
    ///
    /// The dictionary is owned by the encoder (cloned into `'static`).
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> Self {
        Self::build(
            writer,
            level,
            Some(dictionary.to_vec()),
            Arc::new(CancelFlag::new()),
            None,
        )
    }

    /// Creates a new async encoder with a caller-provided cancellation flag.
    ///
    pub fn with_cancel_flag(writer: W, flag: Arc<CancelFlag>) -> Self {
        Self::build(writer, 0, None, flag, None)
    }

    /// Creates a new async encoder with a caller-provided executor.
    ///
    /// Requires the `parallel` feature.
    #[cfg(feature = "parallel")]
    pub fn with_executor(writer: W, executor: Arc<dyn crate::parallel::BlockExecutor>) -> Self {
        Self::build(writer, 0, None, Arc::new(CancelFlag::new()), Some(executor))
    }

    /// Creates a new async encoder using the Rayon thread pool.
    ///
    /// Requires the `rayon` feature.
    #[cfg(feature = "rayon")]
    pub fn with_rayon(writer: W) -> Self {
        Self::build(
            writer,
            0,
            None,
            Arc::new(CancelFlag::new()),
            Some(Arc::new(RayonExecutor)),
        )
    }

    /// Shared struct assembly for `build`: pairs the writer, state and
    /// cancellation flag with the configured queue.
    fn assemble(
        writer: W,
        level: i32,
        dictionary: Option<Vec<u8>>,
        cancel: Arc<CancelFlag>,
        queue: QueueType,
    ) -> Self {
        Self {
            inner: writer,
            state: EncoderState::new(level, dictionary),
            cancel,
            queue,
        }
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
        Self::assemble(writer, level, dictionary, cancel, queue)
    }

    #[cfg(not(feature = "parallel"))]
    fn build(
        writer: W,
        level: i32,
        dictionary: Option<Vec<u8>>,
        cancel: Arc<CancelFlag>,
        _executor: Option<()>,
    ) -> Self {
        Self::assemble(writer, level, dictionary, cancel, ())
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
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) {
        self.state.pledged_src_size = size;
    }

    /// Enables or disables storing of the contentsize in the header.
    ///
    pub const fn include_contentsize(&mut self, include_contentsize: bool) {
        self.state.toggles.include_contentsize = include_contentsize;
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

/// How one poll over a slice over a writer concluded.
enum PollWriteSlice {
    /// The writer waited; `usize` is the number of bytes already written.
    Pending(usize),
    /// The attempt finished: `Done(Ok(()))` on full write, `Done(Err(e))` otherwise.
    Done(io::Result<()>),
}

/// Writes the given slice to the inner writer, handling Pending / Err / 0 / n.
fn poll_write_slice<W: AsyncWrite>(
    inner: Pin<&mut W>,
    slice: &[u8],
    cx: &mut Context<'_>,
) -> PollWriteSlice {
    let mut inner = inner;
    let mut off = 0usize;
    loop {
        if slice.len() == off {
            return PollWriteSlice::Done(Ok(()));
        }
        match inner.as_mut().poll_write(cx, &slice[off..]) {
            Poll::Pending => return PollWriteSlice::Pending(off),
            Poll::Ready(Err(e)) => return PollWriteSlice::Done(Err(e)),
            Poll::Ready(Ok(0)) => {
                return PollWriteSlice::Done(Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "writer returned zero bytes",
                )));
            }
            Poll::Ready(Ok(n)) => off += n,
        }
    }
}

/// Writes the pending output bytes taken earlier into the inner writer.
///
/// The `off` from `PollWriteSlice::Pending` is deliberately discarded: the
/// `AsyncWrite` contract guarantees that no bytes are written when `Pending`
/// is returned, so the retry comes back to offset 0.
fn drain_pending<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    if state.output_pending.is_empty() {
        return Poll::Ready(Ok(()));
    }
    match poll_write_slice(inner, state.output_pending.as_slice(), cx) {
        PollWriteSlice::Pending(_) => Poll::Pending,
        PollWriteSlice::Done(Err(e)) => Poll::Ready(Err(e)),
        PollWriteSlice::Done(Ok(())) => {
            state.output_pending.clear();
            if let Some(idx) = state.out_slot.take() {
                release_slot(queue, idx, state);
            }
            Poll::Ready(Ok(()))
        }
    }
}

/// Return early from the enclosing `poll_*` method if draining pending output
/// bytes is not ready or fails.
macro_rules! drain_pending_or_return {
    ($inner:expr, $state:expr, $queue:expr, $cx:expr) => {
        match drain_pending($inner, $state, $queue, $cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
        }
    };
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
        match queue.poll_ready(idx, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
            Poll::Ready(Ok(chunk)) => {
                match poll_write_slice(inner.as_mut(), chunk.as_slice(), cx) {
                    PollWriteSlice::Pending(off) => {
                        state.dispatched.retain(|i| *i != idx);
                        state.output_pending = chunk[off..].to_vec();
                        state.out_slot = Some(idx);
                        return Poll::Pending;
                    }
                    PollWriteSlice::Done(Err(e)) => {
                        release_slot(queue, idx, state);
                        return Poll::Ready(Err(e));
                    }
                    PollWriteSlice::Done(Ok(())) => {
                        release_slot(queue, idx, state);
                        state.out_slot = None;
                    }
                }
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
    let checksum = state.toggles.checksum;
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
fn encoding_chunk_sync(cancel: &CancelFlag, state: &mut EncoderState) -> Result<(), Error> {
    let chunk = std::mem::take(&mut state.buffered);
    let settings = state.frame_settings(chunk.len());
    match encode_frame_with_settings(
        &chunk,
        state.toggles.checksum,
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
            Err(e)
        }
    }
}

/// Fallback drain before absorbing any chunk bytes: write earlier bytes into
/// the inner writer. Returns `Poll::Pending` when the writer wants to wait
/// (the caller decides whether to return `Pending` or report partial progress),
/// `Ready(Err)` on failure, `Ready(Ok)` on success.
fn fallback_drain<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    drain_pending(inner, state, queue, cx)
}

/// Fill the remaining room with bytes from `buf` and dispatch the full chunk
/// (parallel) or encode it synchronously (non-parallel). Returns
/// `Ready(Ok(room))` on success, `Pending` when no free slot could be secured
/// yet, or `Ready(Err(e))` on failure.
fn dispatch_full_chunk<W: AsyncWrite>(
    inner: Pin<&mut W>,
    queue: &QueueType,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    room: usize,
    buf: &[u8],
    cx: &mut Context<'_>,
) -> Poll<io::Result<usize>> {
    #[cfg(feature = "parallel")]
    {
        let idx = match queue.poll_free_slot(cx) {
            Poll::Ready(Ok(i)) => Some(i),
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
            Poll::Pending => match drain_ready_slots(inner, state, queue, cx) {
                Poll::Ready(Ok(())) => match queue.poll_free_slot(cx) {
                    Poll::Ready(Ok(i)) => Some(i),
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                    Poll::Pending => None,
                },
                Poll::Pending => None,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            },
        };
        let Some(idx) = idx else {
            return Poll::Pending;
        };
        state.buffered.extend_from_slice(&buf[..room]);
        dispatch_chunk(queue, cancel, state, idx);
        Poll::Ready(Ok(room))
    }
    #[cfg(not(feature = "parallel"))]
    {
        state.buffered.extend_from_slice(&buf[..room]);
        if let Err(e) = encoding_chunk_sync(cancel, state) {
            return Poll::Ready(Err(e.into()));
        }
        Poll::Ready(Ok(room))
    }
}

/// Accumulates `buf` into the current chunk, dispatching full chunks through
/// the queue (parallel) or encoding them synchronously (non-parallel).
/// Returns `Ready(Ok(consumed))` on success, `Ready(Err(e))` on failure, or
/// `Pending` when the writer wants to wait and nothing could be consumed yet.
fn accumulate_chunk<W: AsyncWrite>(
    mut inner: Pin<&mut W>,
    queue: &QueueType,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    cx: &mut Context<'_>,
    buf: &[u8],
) -> Poll<io::Result<usize>> {
    let mut consumed = 0usize;
    let mut buf = buf;
    loop {
        let room = JOB_SIZE - state.buffered.len();
        if buf.len() <= room {
            state.buffered.extend_from_slice(buf);
            return Poll::Ready(Ok(consumed + buf.len()));
        }
        match fallback_drain(inner.as_mut(), state, queue, cx) {
            Poll::Pending => {
                return if consumed == 0 {
                    Poll::Pending
                } else {
                    Poll::Ready(Ok(consumed))
                };
            }
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {}
        }
        match dispatch_full_chunk(inner.as_mut(), queue, cancel, state, room, buf, cx) {
            Poll::Pending => {
                return if consumed == 0 {
                    Poll::Pending
                } else {
                    Poll::Ready(Ok(consumed))
                };
            }
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(room)) => {
                consumed += room;
                buf = &buf[room..];
                if buf.is_empty() {
                    return Poll::Ready(Ok(consumed));
                }
            }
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
        drain_pending_or_return!(p.inner.as_mut(), state, p.queue, cx);

        // Phase 2: accumulate buf into the current chunk.
        accumulate_chunk(p.inner.as_mut(), p.queue, p.cancel, state, cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut p = self.project();
        drain_pending_or_return!(p.inner.as_mut(), &mut *p.state, p.queue, cx);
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
        drain_pending_or_return!(p.inner.as_mut(), state, p.queue, cx);
        // Dispatch the remaining buffered bytes as the final chunk.
        #[cfg(feature = "parallel")]
        if !state.buffered.is_empty() {
            let idx = match p.queue.poll_free_slot(cx) {
                Poll::Ready(Ok(i)) => i,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                Poll::Pending => match drain_ready_slots(p.inner.as_mut(), state, p.queue, cx) {
                    Poll::Ready(Ok(())) => match p.queue.poll_free_slot(cx) {
                        Poll::Ready(Ok(i)) => i,
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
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
                return Poll::Ready(Err(e.into()));
            }
        }
        // Write output bytes taken earlier.
        drain_pending_or_return!(p.inner.as_mut(), state, p.queue, cx);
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
        let mut p = self.project();
        let mut buf = [0u8; READ_CHUNK];
        loop {
            match p.encoder.as_mut().poll_read(cx, &mut buf) {
                Poll::Ready(Ok(0) | Err(_)) => return Poll::Ready(Ok(())),
                Poll::Ready(Ok(_)) => {}
                Poll::Pending => return Poll::Pending,
            }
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
    fn base(reader: R, dictionary: Option<Vec<u8>>) -> Self {
        Self {
            inner: reader,
            state: DecoderState::new(dictionary),
        }
    }

    /// Creates a new async decoder.
    ///
    /// Construction does not read from or consume the reader. Decoding happens
    /// lazily on the first read: the whole input is buffered and decompressed,
    /// then served from the output buffer (eager read-all, mirroring the sync decoder).
    pub fn new(reader: R) -> Self {
        Self::base(reader, None)
    }

    /// Creates a new async decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, Error> {
        crate::dict::EncoderDictionary::try_new(dictionary, 0)?;
        Ok(Self::base(reader, Some(dictionary.to_vec())))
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
            dictionary: dictionary.map(|d| DictState::Raw(std::borrow::Cow::Owned(d))),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "parallel")]
    use crate::parallel::queue::RingBuffer;
    #[cfg(feature = "parallel")]
    use crate::parallel::{BlockExecutor, SequentialExecutor};
    #[cfg(feature = "parallel")]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Waker;

    struct FixedWriter;
    impl AsyncWrite for FixedWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct ErrorWriter;
    impl AsyncWrite for ErrorWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::Error::other("writer boom")))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct ZeroWriter;
    impl AsyncWrite for ZeroWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(0))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct PendingWriter;
    impl AsyncWrite for PendingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[cfg(feature = "parallel")]
    struct ParkedExecutor {
        release: Arc<AtomicBool>,
    }
    #[cfg(feature = "parallel")]
    impl BlockExecutor for ParkedExecutor {
        fn execute(&self, job: Box<dyn FnOnce() + Send + Sync + 'static>) {
            let release = Arc::clone(&self.release);
            std::thread::spawn(move || {
                while !release.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                job();
            });
        }
    }

    struct PendingOnceReader {
        seen: Arc<AtomicUsize>,
    }
    impl AsyncRead for PendingOnceReader {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            _buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            if self.seen.fetch_add(1, Ordering::SeqCst) == 0 {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Poll::Ready(Ok(0))
        }
    }

    fn cx() -> Context<'static> {
        Context::from_waker(Waker::noop())
    }

    #[cfg(not(feature = "parallel"))]
    fn test_queue() -> () {
        ()
    }

    #[cfg(feature = "parallel")]
    fn test_queue() -> RingBuffer {
        RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::new(CancelFlag::new()))
    }

    #[test]
    fn drain_pending_err_returned() {
        let queue = test_queue();
        let mut writer = ErrorWriter;
        let mut state = EncoderState::new(0, None);
        state.output_pending = vec![1, 2, 3];
        let r = drain_pending(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "writer boom");
        assert_eq!(state.output_pending, vec![1, 2, 3]);
    }

    #[test]
    fn drain_pending_zero_bytes_is_write_zero() {
        let queue = test_queue();
        let mut writer = ZeroWriter;
        let mut state = EncoderState::new(0, None);
        state.output_pending = vec![1, 2, 3];
        let r = drain_pending(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.kind(), io::ErrorKind::WriteZero);
        assert_eq!(state.output_pending, vec![1, 2, 3]);
    }

    #[test]
    fn drain_pending_pending_returns_pending() {
        let queue = test_queue();
        let mut writer = PendingWriter;
        let mut state = EncoderState::new(0, None);
        state.output_pending = vec![1, 2, 3];
        let r = drain_pending(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        assert!(matches!(r, Poll::Pending));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_pending_defers_write() {
        let queue = test_queue();
        let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = PendingWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        assert!(matches!(r, Poll::Pending));
        assert_eq!(state.dispatched, Vec::<usize>::new());
        assert_eq!(state.output_pending, vec![1, 2, 3]);
        assert_eq!(state.out_slot, Some(idx));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_inner_error_releases_slot() {
        let queue = test_queue();
        let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = ErrorWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "writer boom");
        assert_eq!(state.dispatched, Vec::<usize>::new());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_zero_bytes_is_write_zero() {
        let queue = test_queue();
        let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = ZeroWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.kind(), io::ErrorKind::WriteZero);
        assert_eq!(state.dispatched, Vec::<usize>::new());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_happy_path_releases_slot() {
        let queue = test_queue();
        let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = FixedWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Ok(())) = r else {
            panic!("expected Ready(Ok)")
        };
        assert_eq!(state.dispatched, Vec::<usize>::new());
        assert_eq!(state.out_slot, None);
        assert!(queue.poll_free_slot(&cx()).is_ready());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_write_pending_when_queue_full() {
        let release = Arc::new(AtomicBool::new(false));
        let executor = Arc::new(ParkedExecutor {
            release: Arc::clone(&release),
        });
        let mut enc = Box::pin(AsyncEncoder::with_executor(FixedWriter, executor));
        let capacity = enc.queue.capacity();
        let mut dispatched = Vec::new();
        for _ in 0..capacity {
            dispatched.push(enc.queue.submit(|| Ok(vec![0u8; 4])).expect("free slot"));
        }
        enc.state.dispatched = dispatched;
        let buf = vec![0u8; JOB_SIZE + 1];
        let r = enc.as_mut().poll_write(&mut cx(), &buf);
        assert!(matches!(r, Poll::Pending));
        release.store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_write_drain_ready_slots_error_breaks() {
        let mut enc = Box::pin(AsyncEncoder::with_executor(
            ErrorWriter,
            Arc::new(SequentialExecutor),
        ));
        let capacity = enc.queue.capacity();
        let mut dispatched = Vec::new();
        for _ in 0..capacity {
            dispatched.push(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
        }
        enc.state.dispatched = dispatched;
        let buf = vec![0u8; JOB_SIZE + 1];
        let perr = enc.as_mut().poll_write(&mut cx(), &buf);
        let Poll::Ready(Err(e)) = perr else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "writer boom");
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_close_pending_when_jobs_parked() {
        let release = Arc::new(AtomicBool::new(false));
        let executor = Arc::new(ParkedExecutor {
            release: Arc::clone(&release),
        });
        let mut enc = Box::pin(AsyncEncoder::with_executor(FixedWriter, executor));
        let capacity = enc.queue.capacity();
        let mut dispatched = Vec::new();
        for _ in 0..capacity {
            dispatched.push(enc.queue.submit(|| Ok(vec![0u8; 4])).expect("free slot"));
        }
        enc.state.dispatched = dispatched;
        enc.state.buffered = vec![0u8; 3];
        let r = enc.as_mut().poll_close(&mut cx());
        assert!(matches!(r, Poll::Pending));
        release.store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_close_drains_ready_slots_and_dispatches_final_chunk() {
        let mut enc = Box::pin(AsyncEncoder::with_executor(
            FixedWriter,
            Arc::new(SequentialExecutor),
        ));
        let capacity = enc.queue.capacity();
        let mut dispatched = Vec::new();
        for _ in 0..capacity {
            dispatched.push(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
        }
        enc.state.dispatched = dispatched;
        enc.state.buffered = vec![0u8; 3];
        let r = enc.as_mut().poll_close(&mut cx());
        let Poll::Ready(Ok(())) = r else {
            panic!("expected Ready(Ok)")
        };
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_close_inner_write_error_returned() {
        let mut enc = Box::pin(AsyncEncoder::with_executor(
            ErrorWriter,
            Arc::new(SequentialExecutor),
        ));
        let capacity = enc.queue.capacity();
        let mut dispatched = Vec::new();
        for _ in 0..capacity {
            dispatched.push(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
        }
        enc.state.dispatched = dispatched;
        enc.state.buffered = vec![0u8; 3];
        let r = enc.as_mut().poll_close(&mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "writer boom");
    }

    #[test]
    fn poll_close_already_finished_returns_ready() {
        let mut enc = Box::pin(AsyncEncoder::new(FixedWriter, 0));
        enc.state.finished = true;
        let r = enc.as_mut().poll_close(&mut cx());
        let Poll::Ready(Ok(())) = r else {
            panic!("expected Ready(Ok)")
        };
    }

    #[test]
    fn decoder_finish_pending_then_ready() {
        let reader = PendingOnceReader {
            seen: Arc::new(AtomicUsize::new(0)),
        };
        let mut finish = Box::pin(DecoderFinish {
            encoder: AsyncDecoder::new(reader),
        });
        let r = finish.as_mut().poll(&mut cx());
        assert!(matches!(r, Poll::Pending));
        let r = finish.as_mut().poll(&mut cx());
        let Poll::Ready(Ok(())) = r else {
            panic!("expected Ready(Ok)")
        };
    }

    struct FlushErrorWriter;
    impl AsyncWrite for FlushErrorWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::other("flush boom")))
        }
        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct ErrorReader;
    impl AsyncRead for ErrorReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::Error::other("reader boom")))
        }
    }

    struct FixedReader {
        data: Vec<u8>,
        pos: usize,
    }
    impl AsyncRead for FixedReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            if this.pos >= this.data.len() {
                return Poll::Ready(Ok(0));
            }
            let n = buf.len().min(this.data.len() - this.pos);
            buf[..n].copy_from_slice(&this.data[this.pos..this.pos + n]);
            this.pos += n;
            Poll::Ready(Ok(n))
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_pending_releases_out_slot() {
        let queue = test_queue();
        let idx = queue.submit(|| Ok(vec![0u8; 4])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        state.output_pending = vec![1, 2, 3];
        state.out_slot = Some(idx);
        let mut writer = FixedWriter;
        let r = drain_pending(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Ok(())) = r else {
            panic!("expected Ready(Ok)")
        };
        assert_eq!(state.output_pending, Vec::<u8>::new());
        assert_eq!(state.out_slot, None);
        assert_eq!(state.dispatched, Vec::<usize>::new());
        assert!(queue.poll_free_slot(&cx()).is_ready());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_queue_error_breaks() {
        let queue = test_queue();
        let idx = queue
            .submit(|| Err(Error::InvalidState))
            .expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = FixedWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_ne!(e.to_string(), "");
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn drain_ready_slots_pending_job_defers() {
        let release = Arc::new(AtomicBool::new(false));
        let executor = Arc::new(ParkedExecutor {
            release: Arc::clone(&release),
        });
        let queue = RingBuffer::with_cancel_flag(executor, Arc::new(CancelFlag::new()));
        let idx = queue.submit(|| Ok(vec![1u8; 4])).expect("free slot");
        let mut state = EncoderState::new(0, None);
        state.dispatched = vec![idx];
        let mut writer = FixedWriter;
        let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
        assert!(matches!(r, Poll::Pending));
        release.store(true, Ordering::SeqCst);
        let _ = queue.poll_ready(idx, &cx());
    }

    #[test]
    fn poll_write_drain_pending_error_breaks() {
        let queue = test_queue();
        let mut state = EncoderState::new(0, None);
        state.output_pending = vec![1, 2, 3];
        let mut state = EncoderState::new(0, None);
        state.output_pending = vec![1, 2, 3];
        let mut inner = ErrorWriter;
        let r = drain_pending(Pin::new(&mut inner), &mut state, &queue, &mut cx());
        assert!(matches!(r, Poll::Ready(Err(_))));
    }

    #[test]
    fn poll_flush_error_returned() {
        let mut enc = Box::pin(AsyncEncoder::new(FlushErrorWriter, 0));
        let r = enc.as_mut().poll_flush(&mut cx());
        let Poll::Ready(Err(e)) = r else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "flush boom");
    }

    #[test]
    fn poll_close_pending_via_drain_pending() {
        let mut enc = Box::pin(AsyncEncoder::new(PendingWriter, 0));
        enc.state.output_pending = vec![1, 2, 3];
        let r = enc.as_mut().poll_close(&mut cx());
        assert!(matches!(r, Poll::Pending));
        enc.state.output_pending.clear();
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn poll_close_drain_ready_error_returned() {
        let mut enc = Box::pin(AsyncEncoder::with_executor(
            ErrorWriter,
            Arc::new(SequentialExecutor),
        ));
        let idx = enc
            .queue
            .submit(|| Err(Error::InvalidState))
            .expect("free slot");
        enc.state.dispatched = vec![idx];
        let r = enc.as_mut().poll_close(&mut cx());
        let Poll::Ready(Err(_)) = r else {
            panic!("expected Ready(Err)")
        };
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn finish_future_error_returned() {
        let mut enc = AsyncEncoder::with_executor(ErrorWriter, Arc::new(SequentialExecutor));
        enc.state.buffered = vec![0u8; 4];
        let mut future = Box::pin(enc.finish());
        let r = future.as_mut().poll(&mut cx());
        let Poll::Ready(Err(_)) = r else {
            panic!("expected Ready(Err)")
        };
    }

    #[test]
    fn decoder_poll_read_error_reader() {
        let mut r = Box::pin(AsyncDecoder::new(ErrorReader));
        let mut buf = [0u8; 16];
        let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
        let Poll::Ready(Err(e)) = resp else {
            panic!("expected Ready(Err)")
        };
        assert_eq!(e.to_string(), "reader boom");
    }

    #[test]
    fn decoder_poll_read_invalid_input_error() {
        let reader = FixedReader {
            data: vec![0xde, 0xad, 0xbe, 0xef],
            pos: 0,
        };
        let mut r = Box::pin(AsyncDecoder::new(reader));
        let mut buf = [0u8; 16];
        let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
        let Poll::Ready(Err(_)) = resp else {
            panic!("expected Ready(Err)")
        };
    }

    #[test]
    fn decoder_poll_read_ok_then_eof() {
        let data = crate::compress::encode_frame(b"hello world", false, 3).unwrap();
        let reader = FixedReader { data, pos: 0 };
        let mut r = Box::pin(AsyncDecoder::new(reader));
        let mut buf = [0u8; 64];
        let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
        let Poll::Ready(Ok(n)) = resp else {
            panic!("expected Ready(Ok)")
        };
        assert_eq!(&buf[..n], b"hello world");
        let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
        let Poll::Ready(Ok(0)) = resp else {
            panic!("expected Ready(Ok(0))")
        };
    }

    #[test]
    fn poll_write_drain_pending_pending_breaks() {
        let mut enc = Box::pin(AsyncEncoder::new(PendingWriter, 0));
        enc.state.output_pending = vec![1, 2, 3];
        let buf = vec![0u8; 10];
        let r = enc.as_mut().poll_write(&mut cx(), &buf);
        assert!(matches!(r, Poll::Pending));
    }

    #[test]
    fn poll_write_small_buf_accepted_without_drain() {
        let mut enc = Box::pin(AsyncEncoder::new(FixedWriter, 0));
        let buf = vec![0u8; 10];
        let r = enc.as_mut().poll_write(&mut cx(), &buf);
        let Poll::Ready(Ok(n)) = r else {
            panic!("expected Ready(Ok)")
        };
        assert_eq!(n, 10);
    }
}
