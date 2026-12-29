use std::io::{self, Write};
use std::num::NonZeroU32;
use std::sync::Arc;

use crate::cancel::CancelFlag;
use crate::compress::mt::MtSaltPool;
use crate::error::Error;
use crate::parallel::{BlockExecutor, SequentialExecutor};
use crate::stream::{
    check_pledged_size,
    sync_parallel::{self, JOB_SIZE, ParallelState},
};
use crate::workspace::CompressWorkspace;

use super::encoder::{Encoder, Mode, encoder_base};

impl<W: Write> Encoder<'_, W> {
    pub(super) fn build_parallel(
        writer: W,
        level: i32,
        dictionary: Option<(Arc<[u8]>, Option<NonZeroU32>)>,
        executor: Option<Arc<dyn BlockExecutor>>,
        cancel: &Arc<CancelFlag>,
    ) -> Self {
        let executor = executor.unwrap_or_else(|| Arc::new(SequentialExecutor));
        let parallel = ParallelState::new(executor, Arc::clone(cancel), dictionary);
        let mut encoder = encoder_base(writer, level, None);
        encoder.mode = Mode::Parallel {
            state: Some(parallel),
            custom_executor: None,
            mt_salt_pool: Arc::new(MtSaltPool::new()),
            mt_workspace: CompressWorkspace::new(),
        };
        encoder
    }

    pub(super) fn ensure_parallel_initialized(&mut self) {
        match &mut self.mode {
            Mode::Parallel { state, .. } => {
                if state.is_none() {
                    let bytes = sync_parallel::dict_bytes_and_id(self.dictionary.clone());
                    *state = Some(ParallelState::new(
                        Arc::new(SequentialExecutor),
                        Arc::default(),
                        bytes,
                    ));
                }
            }
        }
    }

    pub(super) fn write_parallel(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.ensure_parallel_initialized();
        let has_custom_executor = match &self.mode {
            Mode::Parallel {
                custom_executor, ..
            } => custom_executor.is_some(),
        };
        match &mut self.mode {
            Mode::Parallel { state, .. } => {
                let Some(state) = state.as_mut() else {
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
                if !has_custom_executor {
                    // Default executor: identical to the non-parallel path — buffer
                    // input and emit a single frame on flush/finish. Per-chunk
                    // dispatch applies only to encoders given a custom executor.
                    state.buffered.extend_from_slice(buf);
                    return Ok(buf.len());
                }
            }
        }
        let mut consumed = 0usize;
        let mut buf = buf;
        while !buf.is_empty() {
            match &mut self.mode {
                Mode::Parallel { state, .. } => {
                    let Some(state) = state.as_mut() else {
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
            }
            self.dispatch_buffered_chunk()?;
        }
        Ok(consumed)
    }

    /// Emits the final frame: retries a pending failed write, encodes via the
    /// MT path when configured, or dispatches the final chunk through the
    /// queue and drains it, restoring the source bytes on failure.
    pub(super) fn emit_final_frame(&mut self) -> Result<(), Error> {
        let custom_executor = match &self.mode {
            Mode::Parallel {
                custom_executor, ..
            } => custom_executor.clone(),
        };
        let workers = self.nb_workers;
        let mt_input = match &mut self.mode {
            Mode::Parallel {
                state,
                mt_salt_pool,
                ..
            } => {
                let Some(state) = state.as_mut() else {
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
                match workers {
                    Some(count) => Some((
                        std::mem::take(&mut state.buffered),
                        state.cancel.clone(),
                        count,
                        Arc::clone(mt_salt_pool),
                    )),
                    None => None,
                }
            }
        };
        if let Some((chunk, cancel, n_workers, salt_pool)) = mt_input {
            let opts = crate::compress::mt::mt_opts_from_encoder(self)?;
            let encoded = match &mut self.mode {
                Mode::Parallel { mt_workspace, .. } => crate::compress::mt::mt_encode_with_pool(
                    &chunk,
                    &opts,
                    n_workers.get(),
                    custom_executor.as_ref(),
                    &cancel,
                    &salt_pool,
                    mt_workspace,
                ),
            };
            let frame = match encoded {
                Ok(frame) => frame,
                Err(e) => {
                    match &mut self.mode {
                        Mode::Parallel { state, .. } => {
                            if let Some(state) = state.as_mut() {
                                state.buffered = chunk;
                            }
                        }
                    }
                    return Err(e);
                }
            };
            let mut offset = 0usize;
            return match crate::stream::write_frame(&mut self.writer, &frame, &mut offset) {
                Ok(()) => Ok(()),
                Err(e) => {
                    match &mut self.mode {
                        Mode::Parallel { state, .. } => {
                            if let Some(state) = state.as_mut() {
                                state.pending_frame = Some((frame, offset));
                            }
                        }
                    }
                    Err(Error::from(e))
                }
            };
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
    pub(super) fn dispatch_buffered_chunk(&mut self) -> Result<(), Error> {
        match &mut self.mode {
            Mode::Parallel { state, .. } => {
                let Some(state) = state.as_mut() else {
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
                    max_block_size: self.max_block_size,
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
        }
    }

    /// Emits a frame for `flush`: retries a pending failed write, encodes via
    /// the MT path when configured, or dispatches the final chunk through the
    /// queue and drains it — identical to the finish path, minus the finished
    /// flag (a flush does not terminate the stream).
    pub(super) fn flush_parallel(&mut self) -> io::Result<()> {
        self.ensure_parallel_initialized();
        self.emit_final_frame().map_err(io::Error::from)
    }
}
