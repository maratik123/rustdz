#[cfg(feature = "parallel")]
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_io::AsyncWrite;
use pin_project_lite::pin_project;

#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::SequentialExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::frame_toggles::FrameToggles;
use crate::parameters::Strategy;
#[cfg(not(feature = "parallel"))]
use crate::workspace::CompressWorkspace;

use super::dispatch::accumulate_chunk;
#[cfg(not(feature = "parallel"))]
use super::dispatch::encoding_chunk_sync;
#[cfg(feature = "parallel")]
use super::dispatch::release_slot;
#[cfg(feature = "parallel")]
use super::dispatch::{dispatch_chunk, drain_ready_slots};
use super::{JOB_SIZE, QueueType};

pin_project! {
    /// Future driving [`AsyncEncoder::finish`] to completion.
    ///
    /// Awaiting it drains the remaining chunk, writes all dispatched frames and
    /// closes the inner writer. Yields `Poll::Pending` while a slot is
    /// `IN_PROGRESS`; once complete the encoder is dropped (writer dropped along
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

pub(super) struct EncoderState {
    pub(super) level: i32,
    pub(super) toggles: FrameToggles,
    pub(super) window_log: Option<std::num::NonZeroU8>,
    pub(super) pledged_src_size: Option<u64>,
    pub(super) enable_ldm: Option<bool>,
    pub(super) target_cblock_size: Option<std::num::NonZeroU32>,
    pub(super) strategy: Option<Strategy>,
    pub(super) hash_log: Option<std::num::NonZeroU8>,
    pub(super) chain_log: Option<std::num::NonZeroU8>,
    pub(super) search_log: Option<std::num::NonZeroU8>,
    pub(super) min_match: Option<crate::compress::params::MinMatch>,
    pub(super) target_length: Option<u32>,
    pub(super) ldm_hash_log: Option<std::num::NonZeroU8>,
    pub(super) ldm_bucket_size_log: Option<std::num::NonZeroU8>,
    pub(super) ldm_min_match: Option<u32>,
    pub(super) ldm_hash_rate_log: Option<std::num::NonZeroU8>,
    pub(super) dictionary: Option<Arc<[u8]>>,
    pub(super) finished: bool,
    /// Input bytes buffered but not yet dispatched.
    pub(super) buffered: Vec<u8>,
    /// Slot indices already dispatched (oldest first).
    #[cfg(feature = "parallel")]
    pub(super) dispatched: VecDeque<usize>,
    /// Output bytes taken from a completed slot and still being written to inner W.
    pub(super) output_pending: Vec<u8>,
    /// Slot index whose data `output_pending` came from (released once drained).
    pub(super) out_slot: Option<usize>,
    /// Reused workspace for the single-thread path.
    #[cfg(not(feature = "parallel"))]
    pub(super) workspace: CompressWorkspace,
    /// Scratch blocks buffer for the single-thread path (capacity retained).
    #[cfg(not(feature = "parallel"))]
    pub(super) blocks: Vec<u8>,
}

impl EncoderState {
    pub(super) fn new(level: i32, dictionary: Option<Vec<u8>>) -> Self {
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
        pub(super) inner: W,
        pub(super) state: EncoderState,
        pub(super) cancel: Arc<CancelFlag>,
        pub(super) queue: QueueType,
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
pub(super) enum PollWriteSlice {
    /// The writer waited; `usize` is the number of bytes already written.
    Pending { written: usize },
    /// The attempt finished: `Done(Ok(()))` on full write, `Done(Err(e))` otherwise.
    Done(io::Result<()>),
}

/// Writes the given slice to the inner writer, handling Pending / Err / 0 / n.
pub(super) fn poll_write_slice<W: AsyncWrite>(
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
#[cfg(feature = "parallel")]
pub(super) fn drain_pending<W: AsyncWrite>(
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

/// Single-thread counterpart of `drain_pending`: no queue, so a drained
/// slot is simply dropped (none is ever recorded without `parallel`).
#[cfg(not(feature = "parallel"))]
pub(super) fn drain_pending<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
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
            state.out_slot = None;
            Poll::Ready(Ok(()))
        }
    }
}

const fn to_poll_err<T>(e: io::Error) -> Poll<io::Result<T>> {
    Poll::Ready(Err(e))
}

#[cfg(feature = "parallel")]
fn drain_pending_or_return<W: AsyncWrite, T, F>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
    to_result: F,
) -> Option<Poll<io::Result<T>>>
where
    F: FnOnce(io::Error) -> Poll<io::Result<T>>,
{
    match drain_pending(inner, state, queue, cx) {
        Poll::Pending => Some(Poll::Pending),
        Poll::Ready(Ok(())) => None,
        Poll::Ready(Err(e)) => Some(to_result(e)),
    }
}

#[cfg(not(feature = "parallel"))]
fn drain_pending_or_return<W: AsyncWrite, T, F>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    cx: &mut Context<'_>,
    to_result: F,
) -> Option<Poll<io::Result<T>>>
where
    F: FnOnce(io::Error) -> Poll<io::Result<T>>,
{
    match drain_pending(inner, state, cx) {
        Poll::Pending => Some(Poll::Pending),
        Poll::Ready(Ok(())) => None,
        Poll::Ready(Err(e)) => Some(to_result(e)),
    }
}

impl<W: AsyncWrite> AsyncWrite for AsyncEncoder<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut p = self.project();
        let state = &mut *p.state;

        // Phase 1: drain output bytes taken earlier.
        #[cfg(feature = "parallel")]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, p.queue, cx, to_poll_err)
        {
            return r;
        }
        #[cfg(not(feature = "parallel"))]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, cx, to_poll_err) {
            return r;
        }

        // Phase 2: accumulate buf into the current chunk.
        #[cfg(feature = "parallel")]
        return accumulate_chunk(p.inner.as_mut(), p.queue, p.cancel, state, cx, buf);
        #[cfg(not(feature = "parallel"))]
        return accumulate_chunk(p.inner.as_mut(), p.cancel, state, cx, buf);
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut p = self.project();
        #[cfg(feature = "parallel")]
        if let Some(r) =
            drain_pending_or_return(p.inner.as_mut(), &mut *p.state, p.queue, cx, to_poll_err)
        {
            return r;
        }
        #[cfg(not(feature = "parallel"))]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), &mut *p.state, cx, to_poll_err) {
            return r;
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
        #[cfg(feature = "parallel")]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, p.queue, cx, to_poll_err)
        {
            return r;
        }
        #[cfg(not(feature = "parallel"))]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, cx, to_poll_err) {
            return r;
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
        if !state.buffered.is_empty()
            && let Err(e) = encoding_chunk_sync(p.cancel, state)
        {
            return Poll::Ready(Err(e.into()));
        }
        // Write output bytes taken earlier.
        #[cfg(feature = "parallel")]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, p.queue, cx, to_poll_err)
        {
            return r;
        }
        #[cfg(not(feature = "parallel"))]
        if let Some(r) = drain_pending_or_return(p.inner.as_mut(), state, cx, to_poll_err) {
            return r;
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
