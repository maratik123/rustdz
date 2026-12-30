use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_io::AsyncWrite;

use crate::cancel::CancelFlag;
#[cfg(not(feature = "parallel"))]
use crate::error::Error;

use super::JOB_SIZE;
#[cfg(feature = "parallel")]
use super::QueueType;
use super::encoder::{EncoderState, drain_pending};
#[cfg(feature = "parallel")]
use super::encoder::{PollWriteSlice, poll_write_slice};

/// Drains all ready slots (oldest first) into the inner writer. Returns
/// `Poll::Ready(Ok(()))` when every dispatched slot is either fully written or
/// still `IN_PROGRESS`, `Poll::Pending` when the inner writer wants to wait.
#[cfg(feature = "parallel")]
pub(super) fn drain_ready_slots<W: AsyncWrite>(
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
pub(super) fn dispatch_chunk(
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
            max_block_size: 0,
            cancel,
        }),
    );
    state.dispatched.push_back(idx);
}

/// Encodes the buffered chunk synchronously (single-thread path) and stores the
/// frame bytes into `output_pending`.
#[cfg(not(feature = "parallel"))]
pub(super) fn encoding_chunk_sync(
    cancel: &CancelFlag,
    state: &mut EncoderState,
) -> Result<(), Error> {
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
            max_block_size: 0,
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
#[cfg(feature = "parallel")]
fn fallback_drain<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    queue: &QueueType,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    drain_pending(inner, state, queue, cx)
}

#[cfg(not(feature = "parallel"))]
fn fallback_drain<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    drain_pending(inner, state, cx)
}

/// Fill the remaining room with bytes from `buf` and dispatch the full chunk
/// through the queue. Returns `Ready(Ok(room))` on success, `Pending` when no
/// free slot could be secured yet, or `Ready(Err(e))` on failure.
#[cfg(feature = "parallel")]
pub(super) fn dispatch_full_chunk<W: AsyncWrite>(
    inner: Pin<&mut W>,
    queue: &QueueType,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    room: usize,
    buf: &[u8],
    cx: &mut Context<'_>,
) -> Poll<io::Result<usize>> {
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

/// Fill the remaining room with bytes from `buf` and encode the full chunk
/// synchronously. Returns `Ready(Ok(room))` on success or `Ready(Err(e))` on
/// failure. `inner` is unused: encoding writes to `state.output_pending`, not
/// directly to the inner writer.
#[cfg(not(feature = "parallel"))]
pub(super) fn dispatch_full_chunk_sync<W: AsyncWrite>(
    _inner: Pin<&mut W>,
    cancel: &Arc<CancelFlag>,
    state: &mut EncoderState,
    room: usize,
    buf: &[u8],
) -> Poll<io::Result<usize>> {
    state.buffered.extend_from_slice(&buf[..room]);
    if let Err(e) = encoding_chunk_sync(cancel, state) {
        return Poll::Ready(Err(e.into()));
    }
    Poll::Ready(Ok(room))
}

/// Accumulates `buf` into the current chunk, dispatching full chunks through
/// the queue. Returns `Ready(Ok(consumed))` on success, `Ready(Err(e))` on
/// failure, or `Pending` when the writer wants to wait and nothing could be
/// consumed yet.
#[cfg(feature = "parallel")]
pub(super) fn accumulate_chunk<W: AsyncWrite>(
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
        let dispatch_result =
            dispatch_full_chunk(inner.as_mut(), queue, cancel, state, room, buf, cx);
        match dispatch_result {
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

/// Single-thread counterpart of `accumulate_chunk`: full chunks are encoded
/// synchronously instead of dispatched through a queue.
#[cfg(not(feature = "parallel"))]
pub(super) fn accumulate_chunk<W: AsyncWrite>(
    mut inner: Pin<&mut W>,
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
        match fallback_drain(inner.as_mut(), state, cx) {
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
        let dispatch_result = dispatch_full_chunk_sync(inner.as_mut(), cancel, state, room, buf);
        match dispatch_result {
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
pub(super) fn release_slot(queue: &QueueType, idx: usize, state: &mut EncoderState) {
    queue.release_slot(idx);
    if state.dispatched.front() == Some(&idx) {
        state.dispatched.pop_front();
    }
}
