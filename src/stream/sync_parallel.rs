//! Parallel-path machinery for the sync `Encoder<W: std::io::Write>` (Phase 6.6).
//!
//! The sync wrapper keeps the existing `Encoder` signature — this module owns
//! the ring-buffer-backed chunking that runs internally when the `parallel`
//! feature is enabled. Output is a concatenation of per-chunk frames (same
//! chunking strategy as the async wrapper). The default executor
//! (`SequentialExecutor`) completes jobs inline, so the fast path behaves like
//! the single-thread path (no parking).
//!
//! Dictionaries are shared as one `Arc<[u8]>` per encoder (created once at
//! construction), and the job closures borrow the chunk and settings fields —
//! steady-state streaming does zero per-chunk heap allocations: the workspace
//! and the output buffers are owned by the ring slot and reused across chunks.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::Arc;

use crate::cancel::CancelFlag;
use crate::compress::FrameSettings;
use crate::compress::{FrameCoreInput, dict_content_size, encode_frame_into_out};
use crate::dict::DictState;
use crate::parallel::queue::RingBuffer;
use crate::stream::make_frame_settings;

/// Input bytes dispatched per job.
pub(crate) const JOB_SIZE: usize = 128 * 1024;

/// Dictionary snapshot taken at construction time: a shared `Arc<[u8]>` so
/// job closures borrow the bytes instead of cloning them. Returns the
/// `(bytes, dict_id)` pair the frame should emit.
pub(crate) fn dict_bytes_and_id(
    dict: Option<DictState<'_>>,
) -> Option<(Arc<[u8]>, Option<core::num::NonZeroU32>)> {
    let d = dict?;
    Some(match d {
        DictState::Raw(s) => (Arc::from(&*s), None),
        DictState::Prepared(p) => (
            Arc::from(p.bytes()),
            core::num::NonZeroU32::new(p.dict_id()),
        ),
        DictState::DecoderPrepared(_) => {
            unreachable!("sync Encoder cannot hold a DecoderPrepared dictionary")
        }
    })
}

/// Everything needed to dispatch one chunk. `chunk` is shared via `Arc`
/// (one allocation for the chunk, no per-job copies); the dictionary is also
/// shared via `Arc`.
pub(crate) struct DispatchInput {
    pub chunk: Arc<[u8]>,
    pub toggles: crate::frame_toggles::FrameToggles,
    pub pledged: Option<u64>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<core::num::NonZeroU32>,
    pub strategy: Option<crate::parameters::Strategy>,
    pub dictionary: Option<(Arc<[u8]>, Option<core::num::NonZeroU32>)>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: Option<core::num::NonZeroU8>,
}

/// Shared state for the parallel path: the ring queue plus the bookkeeping
/// for dispatched slots.
pub(crate) struct ParallelState {
    pub(crate) queue: RingBuffer,
    pub(crate) cancel: Arc<CancelFlag>,
    pub(crate) dictionary_bytes: Option<(Arc<[u8]>, Option<core::num::NonZeroU32>)>,
    pub(crate) dispatched: VecDeque<usize>,
    pub(crate) buffered: Vec<u8>,
    /// Frame bytes + write offset when a writing failed mid-frame. A retry must
    /// continue from the kept offset instead of re-writing the frame (mirrors
    /// the non-parallel `pending`/`pending_offset` guard).
    pub(crate) pending_frame: Option<(Vec<u8>, usize)>,
}

impl ParallelState {
    pub(crate) fn new(
        executor: Arc<dyn crate::parallel::BlockExecutor>,
        cancel: Arc<CancelFlag>,
        dictionary_bytes: Option<(Arc<[u8]>, Option<core::num::NonZeroU32>)>,
    ) -> Self {
        Self {
            queue: RingBuffer::with_cancel_flag(executor, Arc::clone(&cancel)),
            cancel,
            dictionary_bytes,
            dispatched: VecDeque::new(),
            buffered: Vec::new(),
            pending_frame: None,
        }
    }
}

/// Builds the frame settings inside the job closure, borrowing the shared
/// dictionary bytes (never cloning).
fn settings_for(
    toggles: crate::frame_toggles::FrameToggles,
    pledged: Option<u64>,
    strategy: Option<crate::parameters::Strategy>,
    enable_ldm: Option<bool>,
    target_cblock_size: Option<core::num::NonZeroU32>,
    dictionary: Option<&(Arc<[u8]>, Option<core::num::NonZeroU32>)>,
    chunk_len: usize,
) -> FrameSettings<'_> {
    let (dict_id, dictionary_state) = match dictionary {
        None => (None, None),
        Some((bytes, dict_id)) => (
            *dict_id,
            Some(DictState::Raw(std::borrow::Cow::Borrowed(bytes))),
        ),
    };
    let mut settings = make_frame_settings(
        toggles,
        pledged,
        chunk_len,
        dictionary_state,
        enable_ldm,
        target_cblock_size,
        strategy,
    );
    settings.dict_id = dict_id;
    settings
}

/// Dispatch `input.chunk` through the ring buffer on a claimed slot; returns
/// the slot index (caller pushes it to `dispatched`). Blocks until a free slot
/// is claimed — the fast path (`SequentialExecutor`) claims inline.
pub(crate) fn dispatch_chunk(
    queue: &RingBuffer,
    cancel: &Arc<CancelFlag>,
    input: DispatchInput,
) -> Result<usize, DispatchInput> {
    let Some(idx) = queue.wait_free_slot_sync() else {
        return Err(input);
    };
    let cancel = Arc::clone(cancel);
    let DispatchInput {
        chunk,
        toggles,
        pledged,
        enable_ldm,
        target_cblock_size,
        strategy,
        dictionary,
        checksum,
        level,
        window_log,
    } = input;
    queue.dispatch_pooled(idx, move |workspace, blocks, out| {
        let chunk_len = chunk.len();
        let settings = settings_for(
            toggles,
            pledged,
            strategy,
            enable_ldm,
            target_cblock_size,
            dictionary.as_ref(),
            chunk_len,
        );
        encode_frame_into_out(
            FrameCoreInput {
                data: &chunk,
                with_checksum: checksum,
                level,
                window_log,
                settings: &settings,
                dict_size: dict_content_size(&settings),
                cancel: &cancel,
                sub_chunk_size: None,
                job_last: true,
                job_first: true,
            },
            workspace,
            blocks,
            out,
        )
    });
    Ok(idx)
}

/// Write `frame` (from `offset`) into `writer`; on error, return the error and
/// keep the offset so a retry continues from the written point.
pub(crate) fn write_frame<W: Write>(
    writer: &mut W,
    frame: &[u8],
    offset: &mut usize,
) -> io::Result<()> {
    while *offset < frame.len() {
        let n = writer.write(&frame[*offset..])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "writer returned zero bytes",
            ));
        }
        *offset += n;
    }
    Ok(())
}

/// Drain all dispatched slots (oldest first) into the inner writer, releasing
/// each slot afterwards. Blocks on the first dispatched slot until it is
/// READY — the fast path is inline. On a mid-frame write failure the frame
/// and the write offset are kept in `pending_frame` so the caller can retry
/// the same frame; on a worker failure the frame is lost (`pending_frame` is
/// cleared) and the caller restores the source bytes instead.
pub(crate) fn drain_ready<W: Write>(
    queue: &RingBuffer,
    dispatched: &mut VecDeque<usize>,
    writer: &mut W,
    pending_frame: &mut Option<(Vec<u8>, usize)>,
) -> io::Result<()> {
    while let Some(&idx) = dispatched.front() {
        let frame = match queue.wait_ready_sync(idx) {
            Ok(bytes) => bytes,
            Err(e) => {
                queue.release_slot(idx);
                dispatched.pop_front();
                *pending_frame = None;
                return Err(e.into());
            }
        };
        let mut offset = 0usize;
        let write_result = write_frame(writer, &frame, &mut offset);
        if write_result.is_err() {
            // Keep the frame bytes for a retry: clone only on the rare failure
            // path.
            let owned = frame.to_vec();
            drop(frame);
            queue.release_slot(idx);
            dispatched.pop_front();
            *pending_frame = Some((owned, offset));
            return write_result;
        }
        drop(frame);
        queue.release_slot(idx);
        dispatched.pop_front();
        *pending_frame = None;
    }
    Ok(())
}

/// Dispatch `input.chunk` on a free slot and drain every dispatched slot
/// (oldest first, including this one) into `writer`. Returns `Err(input)`
/// (chunk included) when the dispatch was cancelled (the caller must keep
/// `input.chunk`); on drain error the caller restores `input.chunk` iff
/// `pending_frame` is `None` (worker failure, frame lost).
pub(crate) fn dispatch_and_drain<W: Write>(
    queue: &RingBuffer,
    cancel: &Arc<CancelFlag>,
    input: DispatchInput,
    dispatched: &mut VecDeque<usize>,
    pending_frame: &mut Option<(Vec<u8>, usize)>,
    writer: &mut W,
) -> Result<io::Result<()>, DispatchInput> {
    let idx = dispatch_chunk(queue, cancel, input)?;
    dispatched.push_back(idx);
    Ok(drain_ready(queue, dispatched, writer, pending_frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::frame_toggles::FrameToggles;
    use crate::parallel::SequentialExecutor;

    #[test]
    fn dict_bytes_and_id_shares_borrowed_and_owned() {
        let raw = &[1u8, 2, 3];
        let d = dict_bytes_and_id(Some(DictState::Raw(std::borrow::Cow::Borrowed(raw))))
            .expect("borrowed");
        assert_eq!(&*d.0, &[1u8, 2, 3]);
        assert_eq!(d.1, None);
        let d = dict_bytes_and_id(Some(DictState::Raw(std::borrow::Cow::Owned(vec![9u8]))))
            .expect("owned");
        assert_eq!(&*d.0, &[9u8]);
        assert_eq!(d.1, None);
        assert_eq!(dict_bytes_and_id(None), None);
    }

    #[test]
    fn parallel_state_drop_cancels_flag() {
        let flag = Arc::default();
        let state = ParallelState::new(Arc::new(SequentialExecutor), Arc::clone(&flag), None);
        assert!(!flag.is_cancelled());
        drop(state);
        assert!(flag.is_cancelled());
    }

    struct FailAfterN<'a> {
        inner: &'a mut Vec<u8>,
        left: usize,
    }

    impl Write for FailAfterN<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.left == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "failing test writer",
                ));
            }
            let n = buf.len().min(self.left);
            self.inner.extend_from_slice(&buf[..n]);
            self.left -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn drain_ready_worker_failure_clears_pending_and_dispatched() {
        // Err(Error::InvalidState) closure moves nothing; keep it simple.
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::default());
        let idx = ring
            .submit(move || Err(Error::InvalidState))
            .expect("free slot");
        let mut dispatched: VecDeque<usize> = vec![idx].into();
        let mut pending = Some((vec![1u8], 0usize));
        let mut writer = Vec::new();
        let result = drain_ready(&ring, &mut dispatched, &mut writer, &mut pending);
        assert!(result.is_err());
        assert!(pending.is_none());
        assert!(dispatched.is_empty());
    }

    #[test]
    fn drain_ready_mid_frame_write_error_keeps_frame_and_offset() {
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::default());
        let frame = vec![0u8; 10];
        let worker_frame = frame.clone();
        let idx = ring.submit(move || Ok(worker_frame)).expect("free slot");
        let mut dispatched: VecDeque<usize> = vec![idx].into();
        let mut pending = None;
        let mut buf = Vec::new();
        let mut writer = FailAfterN {
            inner: &mut buf,
            left: 2,
        };
        let result = drain_ready(&ring, &mut dispatched, &mut writer, &mut pending);
        assert!(result.is_err());
        assert!(dispatched.is_empty());
        let (kept, offset) = pending.expect("pending frame retained");
        assert_eq!(kept, frame);
        assert_eq!(offset, 2);
        assert_eq!(buf, vec![0u8; 2]);
    }

    #[test]
    fn dispatch_and_drain_cancelled_returns_none_and_leaves_slots() {
        let cancel = Arc::new(CancelFlag::default());
        cancel.cancel();
        let queue = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&cancel));
        let input = DispatchInput {
            chunk: Arc::from(b"data".as_slice()),
            toggles: FrameToggles::default(),
            pledged: None,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            dictionary: None,
            checksum: false,
            level: 1,
            window_log: Some(core::num::NonZeroU8::new(16).unwrap()),
        };
        let mut dispatched: VecDeque<usize> = VecDeque::new();
        let mut pending = None;
        let mut writer = Vec::new();
        let result = dispatch_and_drain(
            &queue,
            &cancel,
            input,
            &mut dispatched,
            &mut pending,
            &mut writer,
        );
        assert!(result.is_err());
        assert!(dispatched.is_empty());
        assert!(pending.is_none());
    }

    #[cfg(feature = "rayon")]
    #[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
    #[test]
    fn parallel_state_drop_cancels_flag_with_rayon_executor() {
        let flag = Arc::new(CancelFlag::default());
        let state = ParallelState::new(
            Arc::new(crate::parallel::RayonExecutor),
            Arc::clone(&flag),
            None,
        );
        assert!(!flag.is_cancelled());
        drop(state);
        assert!(flag.is_cancelled());
    }
}
