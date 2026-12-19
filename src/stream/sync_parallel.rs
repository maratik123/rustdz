//! Parallel-path machinery for the sync `Encoder<W: std::io::Write>` (Phase 6.6).
//!
//! The sync wrapper keeps the existing `Encoder` signature — this module owns
//! the ring-buffer-backed chunking that runs internally when the `parallel`
//! feature is enabled. Output is a concatenation of per-chunk frames (same
//! chunking strategy as the async wrapper). The default executor
//! (`SequentialExecutor`) completes jobs inline, so the fast path behaves like
//! the single-thread path (no parking).

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::Arc;

use crate::cancel::CancelFlag;
use crate::compress::{FrameSettings, encode_frame_with_settings};
use crate::dict::DictState;
use crate::parallel::queue::RingBuffer;
use crate::stream::make_frame_settings;

/// Input bytes dispatched per job.
pub(crate) const JOB_SIZE: usize = 128 * 1024;

/// Dictionary snapshot taken at construction time: owned bytes so job
/// closures can be `'static`/`Send` even when the encoder borrows the
/// dictionary (`with_ref_prefix` / `with_prepared_dictionary`). Returns the
/// `(bytes, dict_id)` pair the frame should emit.
pub(crate) fn dict_bytes_and_id(dict: Option<DictState<'_>>) -> Option<(Vec<u8>, Option<u32>)> {
    let d = dict?;
    Some(match d {
        DictState::Raw(s) => (s.to_vec(), None),
        DictState::Prepared(p) => (p.bytes().to_vec(), Some(p.dict_id())),
        DictState::DecoderPrepared(_) => {
            unreachable!("sync Encoder cannot hold a DecoderPrepared dictionary")
        }
    })
}

/// Everything needed to build frame settings for a chunk dispatched through
/// the queue. Carried in a struct so the helper stays under the argument limit.
pub(crate) struct OwnedFrameInput {
    pub toggles: crate::frame_toggles::FrameToggles,
    pub pledged: Option<u64>,
    pub len: usize,
    pub dictionary_bytes: Option<(Vec<u8>, Option<u32>)>,
    pub enable_ldm: Option<bool>,
    pub target_cblock_size: Option<u32>,
    pub strategy: Option<crate::parameters::Strategy>,
}

/// Builds `FrameSettings<'static>` for a chunk: the dictionary is cloned into
/// an owned `DictState` so the dispatched closure can be `'static`.
pub(crate) fn frame_settings_owned(input: &OwnedFrameInput) -> FrameSettings<'static> {
    // Presence of `dictionary_bytes` means "a raw dictionary is present",
    // even when it is empty; absence is `None`.
    let (dict_id, dictionary) = match input.dictionary_bytes.as_ref() {
        None => (None, None),
        Some((bytes, dict_id)) => (
            *dict_id,
            Some(DictState::Raw(std::borrow::Cow::Owned(bytes.clone()))),
        ),
    };
    let mut settings = make_frame_settings(
        input.toggles,
        input.pledged,
        input.len,
        dictionary,
        input.enable_ldm,
        input.target_cblock_size,
        input.strategy,
    );
    settings.dict_id = dict_id;
    settings
}

/// Shared state for the parallel path: the ring queue plus the bookkeeping
/// for dispatched slots.
pub(crate) struct ParallelState {
    pub(crate) queue: RingBuffer,
    pub(crate) cancel: Arc<CancelFlag>,
    pub(crate) dictionary_bytes: Option<(Vec<u8>, Option<u32>)>,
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
        dictionary_bytes: Option<(Vec<u8>, Option<u32>)>,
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

/// Dispatch `chunk` through the ring buffer on a claimed slot; returns the slot
/// index (caller pushes it to `dispatched`). Blocks until a free slot is
/// claimed — the fast path (`SequentialExecutor`) claims inline.
pub(crate) fn dispatch_chunk(
    queue: &RingBuffer,
    cancel: &Arc<CancelFlag>,
    chunk: Vec<u8>,
    checksum: bool,
    level: i32,
    window_log: u32,
    settings: FrameSettings<'static>,
) -> Option<usize> {
    let idx = queue.wait_free_slot_sync()?;
    let cancel = Arc::clone(cancel);
    queue.dispatch(idx, move || {
        encode_frame_with_settings(&chunk, checksum, level, window_log, &settings, &cancel)
    });
    Some(idx)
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
            Ok(chunk) => chunk,
            Err(e) => {
                queue.release_slot(idx);
                dispatched.pop_front();
                *pending_frame = None;
                return Err(e.into());
            }
        };
        let mut offset = 0usize;
        let write_result = write_frame(writer, &frame, &mut offset);
        queue.release_slot(idx);
        dispatched.pop_front();
        match write_result {
            Ok(()) => {
                *pending_frame = None;
            }
            Err(_) => {
                *pending_frame = Some((frame, offset));
                return write_result;
            }
        }
    }
    Ok(())
}

/// Everything needed to dispatch one full chunk.
pub(crate) struct DispatchInput<'a> {
    pub chunk: &'a [u8],
    pub settings: FrameSettings<'static>,
    pub checksum: bool,
    pub level: i32,
    pub window_log: u32,
}

/// Dispatch `input.chunk` on a free slot and drain every dispatched slot
/// (oldest first, including this one) into `writer`. Returns `None` when the
/// dispatch was cancelled (the caller must keep `input.chunk`); on drain error
/// the caller restores `input.chunk` iff `pending_frame` is `None` (worker
/// failure, frame lost).
pub(crate) fn dispatch_and_drain<W: Write>(
    queue: &RingBuffer,
    cancel: &Arc<CancelFlag>,
    input: &DispatchInput<'_>,
    dispatched: &mut VecDeque<usize>,
    pending_frame: &mut Option<(Vec<u8>, usize)>,
    writer: &mut W,
) -> Option<io::Result<()>> {
    let idx = dispatch_chunk(
        queue,
        cancel,
        input.chunk.to_vec(),
        input.checksum,
        input.level,
        input.window_log,
        input.settings.clone(),
    )?;
    dispatched.push_back(idx);
    Some(drain_ready(queue, dispatched, writer, pending_frame))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::parallel::SequentialExecutor;

    #[test]
    fn dict_bytes_and_id_clones_borrowed_and_owned() {
        let raw = &[1u8, 2, 3];
        assert_eq!(
            dict_bytes_and_id(Some(DictState::Raw(std::borrow::Cow::Borrowed(raw)))),
            Some((vec![1u8, 2, 3], None))
        );
        assert_eq!(
            dict_bytes_and_id(Some(DictState::Raw(std::borrow::Cow::Owned(vec![9u8])))),
            Some((vec![9u8], None))
        );
        assert_eq!(dict_bytes_and_id(None), None);
    }

    #[test]
    fn frame_settings_owned_keeps_empty_raw_dictionary() {
        let input = OwnedFrameInput {
            toggles: crate::frame_toggles::FrameToggles::default_on(),
            pledged: None,
            len: 1,
            dictionary_bytes: Some((Vec::new(), None)),
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
        };
        let settings = frame_settings_owned(&input);
        assert!(
            matches!(settings.dictionary, Some(DictState::Raw(std::borrow::Cow::Owned(ref v))) if v.is_empty())
        );
    }

    #[test]
    fn frame_settings_owned_maps_absent_dictionary_to_none() {
        let input = OwnedFrameInput {
            toggles: crate::frame_toggles::FrameToggles::default_on(),
            pledged: None,
            len: 1,
            dictionary_bytes: None,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
        };
        let settings = frame_settings_owned(&input);
        assert!(settings.dictionary.is_none());
    }

    #[test]
    fn parallel_state_drop_cancels_flag() {
        let flag = Arc::new(CancelFlag::new());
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
        let ring =
            RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::new(CancelFlag::new()));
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
        let ring =
            RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::new(CancelFlag::new()));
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
        let cancel = Arc::new(CancelFlag::new());
        cancel.store_cancelled();
        let queue = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&cancel));
        let input = DispatchInput {
            chunk: b"data",
            settings: FrameSettings {
                magicbytes: None,
                content_size: None,
                dictionary: None,
                dict_id: None,
                block_size_max: 0,
                include_dictid: true,
                enable_ldm: None,
                target_cblock_size: None,
                strategy: None,
            },
            checksum: false,
            level: 1,
            window_log: 16,
        };
        let mut dispatched: VecDeque<usize> = VecDeque::new();
        let mut pending = None;
        let mut writer = Vec::new();
        let result = dispatch_and_drain(
            &queue,
            &cancel,
            &input,
            &mut dispatched,
            &mut pending,
            &mut writer,
        );
        assert!(result.is_none());
        assert!(dispatched.is_empty());
        assert!(pending.is_none());
    }

    #[cfg(feature = "rayon")]
    #[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
    #[test]
    fn parallel_state_drop_cancels_flag_with_rayon_executor() {
        let flag = Arc::new(CancelFlag::new());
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
