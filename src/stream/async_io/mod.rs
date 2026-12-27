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

#[cfg(feature = "parallel")]
use std::collections::VecDeque;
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

use crate::cancel::{CancelFlag, NeverCancelled};

use crate::decompress::frame::{DecoderPipeline, decompress_all_with_dict_into_workspace};
use crate::dict::DictState;
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters::Strategy;
#[cfg(not(feature = "parallel"))]
use crate::workspace::CompressWorkspace;
use crate::workspace::DecompressWorkspace;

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
    window_log: Option<std::num::NonZeroU8>,
    pledged_src_size: Option<u64>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<std::num::NonZeroU32>,
    strategy: Option<Strategy>,
    hash_log: Option<std::num::NonZeroU8>,
    chain_log: Option<std::num::NonZeroU8>,
    search_log: Option<std::num::NonZeroU8>,
    min_match: Option<crate::compress::params::MinMatch>,
    target_length: Option<u32>,
    ldm_hash_log: Option<std::num::NonZeroU8>,
    ldm_bucket_size_log: Option<std::num::NonZeroU8>,
    ldm_min_match: Option<u32>,
    ldm_hash_rate_log: Option<std::num::NonZeroU8>,
    dictionary: Option<Arc<[u8]>>,
    finished: bool,
    /// Input bytes buffered but not yet dispatched.
    buffered: Vec<u8>,
    /// Slot indices already dispatched (oldest first).
    #[cfg(feature = "parallel")]
    dispatched: VecDeque<usize>,
    /// Output bytes taken from a completed slot and still being written to inner W.
    output_pending: Vec<u8>,
    /// Slot index whose data `output_pending` came from (released once drained).
    out_slot: Option<usize>,
    /// Reused workspace for the single-thread path.
    #[cfg(not(feature = "parallel"))]
    workspace: CompressWorkspace,
    /// Scratch blocks buffer for the single-thread path (capacity retained).
    #[cfg(not(feature = "parallel"))]
    blocks: Vec<u8>,
}

impl EncoderState {
    fn new(level: i32, dictionary: Option<Vec<u8>>) -> Self {
        Self {
            level,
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
            dictionary: dictionary.map(Arc::from),
            finished: false,
            buffered: Vec::new(),
            #[cfg(feature = "parallel")]
            dispatched: VecDeque::new(),
            output_pending: Vec::new(),
            out_slot: None,
            #[cfg(not(feature = "parallel"))]
            workspace: CompressWorkspace::new(),
            #[cfg(not(feature = "parallel"))]
            blocks: Vec::new(),
        }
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
    /// The dictionary is stored as one `Arc<[u8]>` (one allocation per
    /// encoder, shared across chunks).
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> Self {
        Self::build(
            writer,
            level,
            Some(dictionary.to_vec()),
            Arc::default(),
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
        Self::build(writer, 0, None, Arc::default(), Some(executor))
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
            Arc::default(),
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
        self.cancel.cancel();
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
    Pending { written: usize },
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
            Poll::Pending => return PollWriteSlice::Pending { written: off },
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
/// A `Pending` result may already have written some bytes, so the pending
/// buffer is advanced by `written` before retrying; otherwise the written
/// prefix would be sent again.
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
        PollWriteSlice::Pending { written } => {
            state.output_pending.drain(..written);
            Poll::Pending
        }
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

/// Drains all ready slots (oldest first) into the inner writer. Returns
/// `Poll::Ready(Ok(()))` when every dispatched slot is either fully written or
/// still `IN_PROGRESS`, `Poll::Pending` when the inner writer wants to wait.
#[cfg(feature = "parallel")]
fn drain_ready_slots<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    let mut inner = inner;
    loop {
        let Some(&idx) = state.dispatched.front() else {
            return Poll::Ready(Ok(()));
        };
        match queue.poll_ready(idx, cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => {
                release_slot(queue, idx, state);
                return Poll::Ready(Err(e.into()));
            }
            Poll::Ready(Ok(chunk)) => {
                // Write while the guard borrow is alive; release the slot
                // only after the guard is dropped (the buffers lock must be
                // free for release_slot).
                enum WriteOutcome {
                    Pending(Vec<u8>),
                    Err(io::Error),
                    Ok,
                }
                let outcome = {
                    let bytes = &*chunk;
                    match poll_write_slice(inner.as_mut(), bytes, cx) {
                        PollWriteSlice::Pending { written: off } => {
                            WriteOutcome::Pending(bytes[off..].to_vec())
                        }
                        PollWriteSlice::Done(Err(e)) => WriteOutcome::Err(e),
                        PollWriteSlice::Done(Ok(())) => WriteOutcome::Ok,
                    }
                };
                drop(chunk);
                match outcome {
                    WriteOutcome::Pending(tail) => {
                        state.dispatched.pop_front();
                        state.output_pending = tail;
                        state.out_slot = Some(idx);
                        return Poll::Pending;
                    }
                    WriteOutcome::Err(e) => {
                        release_slot(queue, idx, state);
                        return Poll::Ready(Err(e));
                    }
                    WriteOutcome::Ok => {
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
    queue: &QueueType,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    idx: usize,
) {
    let chunk = Arc::from(std::mem::take(&mut state.buffered));
    let toggles = state.toggles;
    let pledged = state.pledged_src_size;
    let enable_ldm = state.enable_ldm;
    let target_cblock_size = state.target_cblock_size;
    let strategy = state.strategy;
    let hash_log = state.hash_log;
    let chain_log = state.chain_log;
    let search_log = state.search_log;
    let min_match = state.min_match;
    let target_length = state.target_length;
    let ldm_hash_log = state.ldm_hash_log;
    let ldm_bucket_size_log = state.ldm_bucket_size_log;
    let ldm_min_match = state.ldm_min_match;
    let ldm_hash_rate_log = state.ldm_hash_rate_log;
    let dictionary = state.dictionary.clone();
    let checksum = state.toggles.checksum;
    let level = state.level;
    let window_log = state.window_log;
    let cancel = Arc::clone(cancel);
    let dictionary = dictionary.map(|d| (d, None));
    queue.dispatch_pooled(
        idx,
        crate::stream::encode_chunk_job(crate::stream::ChunkEncodeJobCtx {
            chunk,
            toggles,
            pledged,
            strategy,
            enable_ldm,
            target_cblock_size,
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            dictionary,
            checksum,
            level,
            window_log,
            cancel,
        }),
    );
    state.dispatched.push_back(idx);
}

/// Encodes the buffered chunk synchronously (single-thread path) and stores the
/// frame bytes into `output_pending`.
#[cfg(not(feature = "parallel"))]
fn encoding_chunk_sync(cancel: &CancelFlag, state: &mut EncoderState) -> Result<(), Error> {
    let chunk = std::mem::take(&mut state.buffered);
    let dictionary = state.dictionary.clone().map(|d| (d, None));
    let result = crate::stream::encode_chunk(
        crate::stream::ChunkEncodeCtx {
            chunk: &chunk,
            toggles: state.toggles,
            pledged: state.pledged_src_size,
            strategy: state.strategy,
            enable_ldm: state.enable_ldm,
            target_cblock_size: state.target_cblock_size,
            hash_log: state.hash_log,
            chain_log: state.chain_log,
            search_log: state.search_log,
            min_match: state.min_match,
            target_length: state.target_length,
            ldm_hash_log: state.ldm_hash_log,
            ldm_bucket_size_log: state.ldm_bucket_size_log,
            ldm_min_match: state.ldm_min_match,
            ldm_hash_rate_log: state.ldm_hash_rate_log,
            dictionary: dictionary.as_ref(),
            checksum: state.toggles.checksum,
            level: state.level,
            window_log: state.window_log,
        },
        cancel,
        &mut state.workspace,
        &mut state.blocks,
        &mut state.output_pending,
    );
    if let Err(e) = result {
        state.output_pending.clear();
        state.buffered = chunk;
        return Err(e);
    }
    Ok(())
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
        let _ = (&inner, &queue, &cx);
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
fn release_slot(queue: &QueueType, idx: usize, state: &mut EncoderState) {
    queue.release_slot(idx);
    if state.dispatched.front() == Some(&idx) {
        state.dispatched.pop_front();
    }
}

#[cfg(not(feature = "parallel"))]
const fn release_slot(_queue: &QueueType, _idx: usize, _state: &mut EncoderState) {}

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

        // Phase 2: accumulate buf into the current chunk.
        accumulate_chunk(p.inner.as_mut(), p.queue, p.cancel, state, cx, buf)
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
        let result = p.inner.as_mut().poll_close(cx);
        if matches!(result, Poll::Ready(Ok(()))) {
            state.finished = true;
        }
        result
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

/// State for an async decoder. `AsyncDecoder` has no `pledged_src_size`
/// (eager read-all); the sync writers expose `set_pledged_src_size` for
/// callers that want the size checked up front.
struct DecoderState {
    dictionary: Option<DictState<'static>>,
    single_frame: bool,
    input: Vec<u8>,
    workspace: DecompressWorkspace,
    decoded: Vec<u8>,
    decoded_ready: bool,
    pos: usize,
    window_log_max: Option<std::num::NonZeroU8>,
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
            workspace: DecompressWorkspace::new(),
            decoded: Vec::new(),
            decoded_ready: false,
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
        if !state.decoded_ready {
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
            let workspace = &mut state.workspace;
            let decoded = &mut state.decoded;
            let result = decompress_all_with_dict_into_workspace(
                DecoderPipeline {
                    data: &state.input,
                    single_frame: state.single_frame,
                    dict: state.dictionary.as_ref(),
                    window_log_max: state.window_log_max,
                    magicbytes: state.magicbytes,
                    cancel: NeverCancelled,
                },
                workspace,
                decoded,
            );
            if let Err(e) = result {
                state.decoded.clear();
                return Poll::Ready(Err(io::Error::from(e)));
            }
            state.decoded_ready = true;
            state.input.clear();
            state.pos = 0;
        }
        let out = &state.decoded;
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
mod tests;
