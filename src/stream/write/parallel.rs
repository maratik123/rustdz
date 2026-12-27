use std::io::{self, Write};
use std::num::NonZeroU32;
use std::sync::Arc;

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::parallel::{BlockExecutor, SequentialExecutor};
use crate::stream::{
    check_pledged_size,
    sync_parallel::{self, ParallelState},
};

use super::encoder::{Encoder, encoder_base};

impl<W: Write> Encoder<'_, W> {
    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// The wrapper finishes the stream (and invokes `finish()`) when it is dropped.
    #[cfg(feature = "parallel")]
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
        encoder.parallel = Some(parallel);
        encoder
    }

    #[cfg(feature = "parallel")]
    pub(super) fn ensure_parallel_initialized(&mut self) {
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
    pub(super) fn do_finish_parallel(&mut self) -> Result<(), Error> {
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
    pub(super) fn dispatch_buffered_chunk(&mut self) -> Result<(), Error> {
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
    pub(super) fn flush_parallel(&mut self) -> io::Result<()> {
        self.ensure_parallel_initialized();
        self.emit_final_frame().map_err(io::Error::from)
    }
}
