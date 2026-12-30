//! Streaming MT state machine (16.7): the `ZSTDMT_compressStream2` job
//! lifecycle over a persistent [`RingBuffer`].
//!
//! Jobs are prepared from `in_buff` (one job per `job_size`, or the whole
//! remainder on flush/end), dispatched in order through the ring, and flushed
//! in order (`done_job_id` advances only after a job is fully flushed).
//! `job_ready` marks a prepared job that could not be dispatched because the
//! ring was full (C `POOL_tryAdd` failure): the prepared job is kept and
//! retried on the next pass instead of creating a new one. The serial LDM
//! gate runs at dispatch time, in job order, mirroring
//! `ZSTDMT_serialState_genSequences` — not as a bulk precompute.
//!
//! The ring and salt pool are created once and reused across calls; only the
//! per-frame state (`done_job_id`/`next_job_id`/`job_ready`/buffers) is
//! reset by [`IncrementalMtState::init`] / [`IncrementalMtState::abandon`].

use std::num::NonZeroU8;
use std::sync::Arc;

use crate::cancel::CancelCheck;
use crate::compress::frame::settings::ResolvedFrame;
use crate::compress::frame::{
    FrameSettings, JobBlocksInput, ResolveHeaderInitInput, encode_job_blocks_into_out,
    resolve_header_init, write_frame_header_once,
};
use crate::compress::incremental::{
    EndDirective, IncrementalResult, flush_vec_out, pledged_mismatch,
};
use crate::compress::ldm::{
    LdState, LdmOverrides, LdmParams, RawSeqStore, fill_dict_hash_table, generate_sequences,
    resolve_enable_ldm, window_update,
};
use crate::compress::params::CParams;
use crate::dict::state::{DictState, dict_prefix};
use crate::error::Error;
use crate::parallel::SequentialExecutor;
use crate::parallel::queue::RingBuffer;
use xxhash_rust::xxh64::Xxh64;

use super::SUB_CHUNK_SIZE;
use super::dispatch::join_and_release;
use super::encode::MtSaltPool;
use super::options::{mt_overlap_size, target_job_log};

/// Runtime serial state (C `SerialState`): the LDM hash-table state and the
/// frame checksum, advanced per job at dispatch time in job order.
pub(crate) struct SerialState {
    next_job_id: u32,
    enabled: bool,
    ldm_params: Option<LdmParams>,
    ld_state: Option<LdState>,
    xxh: Xxh64,
    checksum: bool,
    job_size: usize,
    /// Dictionary + dispatched chunks, in virtual-frame order: LDM sequence
    /// generation indexes into this buffer, like C's contiguous source.
    virtual_frame: Vec<u8>,
}

impl SerialState {
    pub(crate) const fn new() -> Self {
        Self {
            next_job_id: 0,
            enabled: false,
            ldm_params: None,
            ld_state: None,
            xxh: Xxh64::new(0),
            checksum: false,
            job_size: 0,
            virtual_frame: Vec::new(),
        }
    }

    /// Mirrors `ZSTDMT_serialState_reset`: zero the LDM tables, load the
    /// dictionary hash table, reset the checksum state.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidBlock` when the dictionary offset does not fit
    /// in the window-relative `u32` referential.
    pub(crate) fn reset(
        &mut self,
        enabled: bool,
        params: &CParams,
        job_size: usize,
        dict: &[u8],
        overrides: LdmOverrides,
        checksum: bool,
    ) -> Result<(), Error> {
        self.next_job_id = 0;
        self.job_size = job_size;
        self.checksum = checksum;
        self.enabled = enabled;
        self.virtual_frame = dict.to_vec();
        if checksum {
            self.xxh = Xxh64::new(0);
        }
        if enabled {
            let ldm_params = LdmParams::with_overrides(params, &overrides);
            let mut state = LdState::new(-2, &ldm_params);
            if !dict.is_empty() {
                window_update(&mut state, 0, dict.len(), false, true)?;
                fill_dict_hash_table(&mut state, dict, &ldm_params)?;
                state.loaded_dict_end = u32::try_from(
                    i64::try_from(dict.len()).map_err(|_| Error::InvalidBlock)? - state.base,
                )
                .map_err(|_| Error::InvalidBlock)?;
            }
            self.ld_state = Some(state);
            self.ldm_params = Some(ldm_params);
        } else {
            self.ld_state = None;
            self.ldm_params = None;
        }
        Ok(())
    }

    /// Mirrors `ZSTDMT_serialState_genSequences`: generate this job's LDM
    /// sequences and advance the checksum, only when it is this job's turn
    /// (`next_job_id == job_id`). Returns the store for the job, or `None`
    /// when LDM is disabled / the job was skipped past.
    ///
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when the gate has not reached `job_id`
    /// (jobs must be generated in order) or the LDM generation fails.
    pub(crate) fn gen_sequences(
        &mut self,
        job_id: u32,
        chunk: &[u8],
    ) -> Result<Option<RawSeqStore>, Error> {
        match self.next_job_id.cmp(&job_id) {
            std::cmp::Ordering::Equal => {
                let store = if self.enabled {
                    let Some(ldm_params) = &self.ldm_params else {
                        return Err(Error::InvalidState);
                    };
                    let Some(ld) = &mut self.ld_state else {
                        return Err(Error::InvalidState);
                    };
                    let start = self.virtual_frame.len();
                    self.virtual_frame.extend_from_slice(chunk);
                    let capacity = self.job_size / (ldm_params.min_match_length as usize);
                    window_update(
                        ld,
                        i64::try_from(start).map_err(|_| Error::InvalidBlock)?,
                        chunk.len(),
                        false,
                        job_id == 0,
                    )?;
                    let mut new_store = RawSeqStore::new(capacity.max(1));
                    generate_sequences(
                        ld,
                        &mut new_store,
                        ldm_params,
                        &self.virtual_frame,
                        start,
                        start + chunk.len(),
                    )?;
                    Some(new_store)
                } else {
                    None
                };
                if self.checksum && !chunk.is_empty() {
                    self.xxh.update(chunk);
                }
                self.next_job_id += 1;
                Ok(store)
            }
            std::cmp::Ordering::Less => Err(Error::InvalidState),
            std::cmp::Ordering::Greater => {
                // Skipped past this job (C `ensureFinished` on a prior error).
                Ok(None)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MtStage {
    Uninitialized,
    Initialized,
    FrameComplete,
}

/// A prepared (but not yet dispatched) job: `job_ready` in C terms.
struct PreparedJob {
    chunk: Vec<u8>,
    prefix: Vec<u8>,
    last: bool,
}

#[derive(Clone, Copy)]
struct PendingJob {
    handle: usize,
    last: bool,
}

/// Frame header decisions fixed at construction: whether the header carries
/// the content size and whether a content checksum is emitted.
#[derive(Debug, Clone, Copy)]
struct FrameFlags {
    include_contentsize: bool,
    with_checksum: bool,
}

/// Job/ring lifecycle within one frame: a prepared job awaiting a free ring
/// slot, the last job dispatched, and all dispatched jobs flushed. All three
/// track the same dispatch/flush progression and reset together.
#[derive(Debug, Clone, Copy)]
struct RingState {
    job_ready: bool,
    frame_ended: bool,
    all_jobs_completed: bool,
}

impl RingState {
    const fn initial() -> Self {
        Self {
            job_ready: false,
            frame_ended: false,
            all_jobs_completed: true,
        }
    }
}

/// Streaming MT state over a persistent ring. Created once (ring + salt
/// pool); per-frame state is reset by `init`/`abandon`, mirroring C
/// `ZSTDMT_initCStream_internal` / `ZSTDMT_waitForPendingJobs`.
pub(crate) struct IncrementalMtState<'a> {
    settings: &'a FrameSettings<'a>,
    level: i32,
    window_log: Option<NonZeroU8>,
    pledged: Option<u64>,
    src_size_hint: u32,
    frame_flags: FrameFlags,
    ring: RingBuffer,
    salt_pool: Arc<MtSaltPool>,
    done_job_id: u32,
    next_job_id: u32,
    ring_state: RingState,
    serial: SerialState,
    stage: MtStage,
    resolved: Option<ResolvedFrame>,
    frame_pledged: Option<u64>,
    job_size: usize,
    overlap_size: usize,
    ldm_enabled: bool,
    header_emitted: bool,
    in_buff: Vec<u8>,
    out_buff: Vec<u8>,
    fed: usize,
    prev_tail: Vec<u8>,
    pending: Vec<PendingJob>,
    prepared: Option<PreparedJob>,
}

impl<'a> IncrementalMtState<'a> {
    pub(crate) fn new(
        settings: &'a FrameSettings<'a>,
        level: i32,
        window_log: Option<NonZeroU8>,
        pledged: Option<u64>,
        src_size_hint: u32,
        include_contentsize: bool,
        with_checksum: bool,
    ) -> Self {
        Self {
            settings,
            level,
            window_log,
            pledged,
            src_size_hint,
            frame_flags: FrameFlags {
                include_contentsize,
                with_checksum,
            },
            // Fresh ring flag: only `Drop` cancels it, so it never conflates
            // "ring full" with "cancelled" during a frame.
            ring: RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::default()),
            salt_pool: Arc::new(MtSaltPool::new()),
            done_job_id: 0,
            next_job_id: 0,
            ring_state: RingState::initial(),
            serial: SerialState::new(),
            stage: MtStage::Uninitialized,
            resolved: None,
            frame_pledged: None,
            job_size: 0,
            overlap_size: 0,
            ldm_enabled: false,
            header_emitted: false,
            in_buff: Vec::new(),
            out_buff: Vec::new(),
            fed: 0,
            prev_tail: Vec::new(),
            pending: Vec::new(),
            prepared: None,
        }
    }

    /// Resets session state, keeping the persistent ring and salt pool.
    pub(crate) fn reset_session(&mut self) {
        let _ = self.wait_for_pending_jobs();
        self.release_all_job_resources();
        self.stage = MtStage::Uninitialized;
        self.resolved = None;
        self.frame_pledged = None;
        self.done_job_id = 0;
        self.next_job_id = 0;
        self.ring_state = RingState::initial();
        self.job_size = 0;
        self.overlap_size = 0;
        self.ldm_enabled = false;
        self.header_emitted = false;
        self.fed = 0;
        self.serial = SerialState::new();
    }

    /// Joins every dispatched job to `Ready` in order, releasing its slot and
    /// discarding its output. Returns the first non-`Cancelled` job error.
    fn wait_for_pending_jobs(&mut self) -> Option<Error> {
        let handles: Vec<usize> = self.pending.iter().map(|pending| pending.handle).collect();
        self.pending.clear();
        join_and_release(&self.ring, &handles)
    }

    /// Mirrors `ZSTDMT_releaseAllJobResources`: release every remaining job
    /// slot, clear the prepared job and `in_buff`, and mark all jobs
    /// completed. Callers join pending jobs first (`wait_for_pending_jobs`).
    fn release_all_job_resources(&mut self) {
        for pending in self.pending.drain(..) {
            self.ring.release_slot(pending.handle);
        }
        self.in_buff.clear();
        self.prepared = None;
        self.ring_state.job_ready = false;
        self.ring_state.all_jobs_completed = true;
        self.header_emitted = false;
        self.out_buff.clear();
        self.prev_tail.clear();
    }

    /// Abandon the current frame: join pending jobs and release all job
    /// resources, then reset `done_job_id`/`next_job_id`/`job_ready`. The
    /// next `compress_stream2` call re-inits. Returns the first non-`Cancelled`
    /// job error, else `Error::Cancelled` (mirroring `abandon_dispatched`).
    pub(crate) fn abandon(&mut self) -> Error {
        let first = self.wait_for_pending_jobs();
        self.release_all_job_resources();
        self.done_job_id = 0;
        self.next_job_id = 0;
        self.ring_state.job_ready = false;
        self.stage = MtStage::Uninitialized;
        first.unwrap_or(Error::Cancelled)
    }

    /// Mirrors `ZSTDMT_initCStream_internal`: wait for pending jobs before
    /// resolving the frame, then reset `done_job_id`/`next_job_id`/
    /// `frame_ended`/`all_jobs_completed` and the serial state. On an `End`
    /// first call with no pledged size, the first input length auto-pledges
    /// the frame (as in the serial `init_frame`).
    ///
    /// # Errors
    ///
    /// Returns `Error` for a prepared dictionary or a parameter failure.
    fn init(&mut self, directive: EndDirective, first_len: usize) -> Result<(), Error> {
        if !self.ring_state.all_jobs_completed {
            let _ = self.wait_for_pending_jobs();
        }
        self.release_all_job_resources();
        if matches!(
            self.settings.dictionary,
            Some(DictState::Prepared(_) | DictState::DecoderPrepared(_))
        ) {
            return Err(Error::InvalidArgument(
                "multithread not supported with prepared dictionary",
            ));
        }
        let auto = if directive == EndDirective::End && self.pledged.is_none() {
            Some(first_len as u64)
        } else {
            None
        };
        let frame_pledged = self.pledged.or(auto);
        let params_size = match frame_pledged {
            Some(p) => p,
            None => u64::from(self.src_size_hint),
        };
        let header_content_size = if self.frame_flags.include_contentsize {
            frame_pledged
        } else {
            None
        };
        let single_check = if self.frame_flags.include_contentsize {
            frame_pledged
        } else {
            None
        };
        let resolved = resolve_header_init(&ResolveHeaderInitInput::from_pledged(
            self.level,
            self.window_log,
            self.settings,
            params_size,
            header_content_size,
            single_check,
            self.frame_flags.with_checksum,
        ))?;
        let ldm_enabled = self.settings.enable_ldm.unwrap_or_else(|| {
            resolve_enable_ldm(
                resolved.params.strategy,
                u32::from(resolved.params.window_log.get()),
            )
        });
        let job_log = target_job_log(
            i32::from(resolved.params.window_log.get()),
            resolved.params.chain_log.get(),
            resolved.params.strategy,
            ldm_enabled,
        );
        let overlap_size = mt_overlap_size(
            i32::from(resolved.params.window_log.get()),
            resolved.params.strategy,
            ldm_enabled,
            job_log,
            None,
        );
        let job_size = (1usize << job_log).max(overlap_size);
        let dict_bytes: Vec<u8> = match &self.settings.dictionary {
            Some(d) => dict_prefix(d).to_vec(),
            None => Vec::new(),
        };
        self.serial.reset(
            ldm_enabled,
            &resolved.params,
            job_size,
            &dict_bytes,
            LdmOverrides {
                hash_log: self.settings.ldm_hash_log,
                bucket_size_log: self.settings.ldm_bucket_size_log,
                min_match: self.settings.ldm_min_match,
                hash_rate_log: self.settings.ldm_hash_rate_log,
            },
            self.frame_flags.with_checksum,
        )?;
        self.resolved = Some(resolved);
        self.frame_pledged = frame_pledged;
        self.job_size = job_size;
        self.overlap_size = overlap_size;
        self.ldm_enabled = ldm_enabled;
        self.done_job_id = 0;
        self.next_job_id = 0;
        self.ring_state.job_ready = false;
        self.ring_state.frame_ended = false;
        self.ring_state.all_jobs_completed = false;
        self.fed = 0;
        self.stage = MtStage::Initialized;
        Ok(())
    }

    fn dispatchable_len(&self, directive: EndDirective) -> Option<usize> {
        if self.job_size > 0 && self.in_buff.len() >= self.job_size {
            Some(self.job_size)
        } else if (directive == EndDirective::End && !self.ring_state.frame_ended)
            || (directive == EndDirective::Flush && !self.in_buff.is_empty())
        {
            Some(self.in_buff.len())
        } else {
            None
        }
    }

    fn dispatch_prepared<C2: CancelCheck>(
        &mut self,
        prepared: PreparedJob,
        handle: usize,
        cancel: &C2,
    ) -> Result<(), Error> {
        let job_id = self.next_job_id;
        let PreparedJob {
            chunk,
            prefix,
            last,
        } = prepared;
        let mut store = self.serial.gen_sequences(job_id, &chunk)?;
        let Some(resolved) = &self.resolved else {
            return Err(Error::InvalidState);
        };
        let max_block_size =
            u32::try_from(resolved.block_size_max).map_err(|_| Error::InvalidBlock)?;
        let (
            level,
            window_log,
            strategy,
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
        ) = (
            self.level,
            self.window_log,
            self.settings.strategy,
            self.settings.target_cblock_size,
            self.settings.hash_log,
            self.settings.chain_log,
            self.settings.search_log,
            self.settings.min_match,
            self.settings.target_length,
            self.settings.ldm_hash_log,
            self.settings.ldm_bucket_size_log,
            self.settings.ldm_min_match,
            self.settings.ldm_hash_rate_log,
        );
        let (row_hash_salt, row_hash_salt_entropy) = self.salt_pool.initial(job_id as usize);
        let salt_pool = Arc::clone(&self.salt_pool);
        let job_first = job_id == 0;
        self.ring
            .dispatch_pooled_scoped(handle, move |workspace, _, out| {
                let result = encode_job_blocks_into_out(
                    JobBlocksInput {
                        data: &chunk,
                        prefix: &prefix,
                        level,
                        window_log,
                        sub_chunk_size: Some(SUB_CHUNK_SIZE),
                        job_last: last,
                        job_first,
                        cancel,
                        strategy,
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
                        max_block_size,
                        external_seqs: store.as_mut(),
                        row_hash_salt,
                        row_hash_salt_entropy,
                    },
                    workspace,
                    out,
                );
                if result.is_ok() {
                    salt_pool.store(
                        job_id as usize,
                        (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
                    );
                }
                result
            });
        self.pending.push(PendingJob { handle, last });
        self.next_job_id += 1;
        self.ring_state.job_ready = false;
        Ok(())
    }

    /// Prepare (if needed) and dispatch one job. Returns `false` when there
    /// is no dispatchable chunk, or when the ring is full — in the latter
    /// case the job stays prepared with `job_ready` set and no new job is
    /// created (C `ZSTDMT_createCompressionJob` pool-shortage path).
    fn dispatch_one<C2: CancelCheck>(
        &mut self,
        directive: EndDirective,
        cancel: &C2,
    ) -> Result<bool, Error> {
        if self.ring_state.job_ready {
            let Some(prepared) = self.prepared.take() else {
                self.ring_state.job_ready = false;
                return Ok(false);
            };
            let Some(handle) = self.ring.try_claim_free_slot() else {
                self.prepared = Some(prepared);
                self.ring_state.job_ready = true;
                return Ok(false);
            };
            self.dispatch_prepared(prepared, handle, cancel)?;
            return Ok(true);
        }
        let Some(chunk_len) = self.dispatchable_len(directive) else {
            return Ok(false);
        };
        let chunk: Vec<u8> = self.in_buff.drain(..chunk_len).collect();
        let job_id = self.next_job_id;
        let last = directive == EndDirective::End;
        if last {
            self.ring_state.frame_ended = true;
        }
        let prefix = if job_id == 0 {
            match &self.settings.dictionary {
                Some(d) => dict_prefix(d).to_vec(),
                None => Vec::new(),
            }
        } else {
            self.prev_tail.clone()
        };
        self.prev_tail = if chunk.is_empty() {
            Vec::new()
        } else {
            chunk[chunk.len().saturating_sub(self.overlap_size)..].to_vec()
        };
        let prepared = PreparedJob {
            chunk,
            prefix,
            last,
        };
        let Some(handle) = self.ring.try_claim_free_slot() else {
            self.prepared = Some(prepared);
            self.ring_state.job_ready = true;
            return Ok(false);
        };
        self.dispatch_prepared(prepared, handle, cancel)?;
        Ok(true)
    }

    /// Flush every pending job into `out_buff` in dispatch order, advancing
    /// `done_job_id` only after a job is fully flushed. Writes the frame
    /// header on the first job and the checksum on the last job.
    fn flush_pending(&mut self) -> Result<(), Error> {
        while let Some(pending) = self.pending.first().copied() {
            match self.ring.wait_ready_sync(pending.handle) {
                Ok(bytes) => {
                    if !self.header_emitted {
                        let Some(resolved) = &self.resolved else {
                            return Err(Error::InvalidState);
                        };
                        write_frame_header_once(
                            &resolved.header,
                            self.settings,
                            &mut self.out_buff,
                        )?;
                        self.header_emitted = true;
                    }
                    self.out_buff.extend_from_slice(&bytes);
                    drop(bytes);
                    if pending.last && self.frame_flags.with_checksum {
                        let checksum =
                            u32::try_from(self.serial.xxh.digest() & 0xFFFF_FFFF).unwrap_or(0);
                        crate::format::checksum::write_checksum(checksum, &mut self.out_buff);
                    }
                    self.ring.release_slot(pending.handle);
                    self.pending.remove(0);
                    self.done_job_id += 1;
                }
                Err(e) => {
                    self.ring.release_slot(pending.handle);
                    self.pending.remove(0);
                    return Err(e);
                }
            }
        }
        if self.done_job_id == self.next_job_id
            && !self.ring_state.job_ready
            && self.in_buff.is_empty()
        {
            self.ring_state.all_jobs_completed = self.ring_state.frame_ended;
        }
        Ok(())
    }

    fn flush_out(&mut self, dst: &mut [u8]) -> usize {
        flush_vec_out(&mut self.out_buff, dst)
    }

    /// Compresses `src` into `dst` under `directive`, dispatching jobs
    /// through the persistent ring and flushing them in order.
    ///
    /// # Errors
    ///
    /// Returns `Error` when cancelled (after abandoning pending jobs), the
    /// pledged size mismatches the input, or a job fails.
    pub(crate) fn compress_stream2<C2: CancelCheck>(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
        directive: EndDirective,
        cancel: &C2,
    ) -> Result<IncrementalResult, Error> {
        if cancel.is_cancelled() {
            return Err(self.abandon());
        }
        if self.stage == MtStage::FrameComplete {
            self.reset_session();
        }
        if self.ring_state.frame_ended
            && self.pending.is_empty()
            && !self.ring_state.job_ready
            && self.in_buff.is_empty()
        {
            let produced = self.flush_out(dst);
            if self.out_buff.is_empty() {
                self.stage = MtStage::FrameComplete;
                if src.is_empty() {
                    return Ok(IncrementalResult {
                        consumed: 0,
                        produced,
                        remaining: 0,
                    });
                }
                self.reset_session();
            } else {
                return Ok(IncrementalResult {
                    consumed: 0,
                    produced,
                    remaining: self.out_buff.len(),
                });
            }
        }
        if self.stage == MtStage::Uninitialized {
            self.init(directive, src.len())?;
        }
        self.in_buff
            .try_reserve(src.len())
            .map_err(Error::OutOfMemory)?;
        self.in_buff.extend_from_slice(src);
        self.fed += src.len();
        if pledged_mismatch(self.frame_pledged, self.fed, directive) {
            return Err(Error::InvalidArgument(
                "pledged size does not match actual input size",
            ));
        }
        loop {
            let dispatched = match self.dispatch_one(directive, cancel) {
                Ok(v) => v,
                Err(e) => {
                    self.abandon();
                    return Err(e);
                }
            };
            if let Err(e) = self.flush_pending() {
                self.abandon();
                return Err(e);
            }
            // No dispatchable chunk and no prepared job: done. A prepared
            // job (`job_ready`) retries after `flush_pending` freed slots.
            if !dispatched && !self.ring_state.job_ready {
                break;
            }
        }
        let produced = self.flush_out(dst);
        let remaining = self.out_buff.len();
        if directive == EndDirective::End && remaining == 0 {
            self.stage = MtStage::FrameComplete;
        }
        Ok(IncrementalResult {
            consumed: src.len(),
            produced,
            remaining,
        })
    }
}

#[cfg(all(feature = "parallel", test))]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::FrameSettings;
    use crate::compress::block::DEFAULT_MAX_BLOCK_SIZE;
    use crate::compress::parity_fixtures::fill_deterministic;
    use crate::test_util::decompress_golden;
    use std::assert_matches;
    use std::num::NonZeroU8;

    fn settings_for(pledged: Option<u64>) -> FrameSettings<'static> {
        FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: pledged,
            dictionary: None,
            include_dictid: true,
            enable_ldm: Some(false),
            ..Default::default()
        }
    }

    fn collect_stream(
        settings: &FrameSettings<'_>,
        pledged: Option<u64>,
        steps: &[(usize, EndDirective)],
        data: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let mut state = IncrementalMtState::new(
            settings,
            3,
            Some(NonZeroU8::new(17).ok_or(Error::InvalidBlock)?),
            pledged,
            0,
            true,
            false,
        );
        let mut out = Vec::new();
        let mut dst = vec![0u8; 1 << 20];
        let mut off = 0usize;
        for &(len, dir) in steps {
            let r =
                state.compress_stream2(&data[off..off + len], &mut dst, dir, &NeverCancelled)?;
            assert_eq!(r.consumed, len);
            assert_eq!(r.remaining, 0);
            out.extend_from_slice(&dst[..r.produced]);
            off += len;
        }
        Ok(out)
    }

    #[test]
    fn streaming_mt_roundtrip_chunked() {
        let data = fill_deterministic(2 * 1024 * 1024);
        let settings = settings_for(Some(data.len() as u64));
        let out = collect_stream(
            &settings,
            Some(data.len() as u64),
            &[
                (512 * 1024, EndDirective::Continue),
                (512 * 1024, EndDirective::Continue),
                (512 * 1024, EndDirective::Continue),
                (512 * 1024, EndDirective::End),
            ],
            &data,
        )
        .unwrap();
        assert_eq!(decompress_golden(&out, None), data);
    }

    #[test]
    fn streaming_mt_abandon_with_pending_job_discards_and_next_call_succeeds() {
        let settings = settings_for(None);
        let mut state = IncrementalMtState::new(
            &settings,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            true,
            false,
        );
        state.init(EndDirective::Continue, 0).unwrap();
        let data = fill_deterministic(1024 * 1024);
        state.in_buff.extend_from_slice(&data);
        assert!(
            state
                .dispatch_one(EndDirective::Continue, &NeverCancelled)
                .unwrap()
        );
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.next_job_id, 1);
        assert!(matches!(state.abandon(), Error::Cancelled));
        assert!(state.ring.all_slots_free());
        assert_eq!(state.done_job_id, 0);
        assert_eq!(state.next_job_id, 0);
        assert!(!state.ring_state.job_ready);
        let second = fill_deterministic(4096);
        let mut dst = vec![0u8; 1 << 20];
        let r = state
            .compress_stream2(&second, &mut dst, EndDirective::End, &NeverCancelled)
            .unwrap();
        assert_eq!(r.remaining, 0);
        assert_eq!(decompress_golden(&dst[..r.produced], None), second);
    }

    #[test]
    fn streaming_mt_job_ready_when_ring_full_not_cancelled() {
        let settings = settings_for(None);
        let mut state = IncrementalMtState::new(
            &settings,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            true,
            false,
        );
        state.init(EndDirective::Continue, 0).unwrap();
        // Fill the ring with dispatched (unflushed) jobs until the next
        // dispatch can only prepare a job: job_ready, not a Cancelled error.
        state
            .in_buff
            .extend_from_slice(&fill_deterministic(64 * 1024 * 1024));
        let mut dispatched = 0usize;
        while state
            .dispatch_one(EndDirective::Continue, &NeverCancelled)
            .unwrap()
        {
            dispatched += 1;
        }
        assert!(state.ring_state.job_ready);
        assert_eq!(state.pending.len(), state.ring.capacity());
        assert!(dispatched > 0);
        assert!(!state.ring.cancel_flag().is_cancelled());
        assert!(matches!(state.abandon(), Error::Cancelled));
        assert!(state.ring.all_slots_free());
        assert!(!state.ring_state.job_ready);
    }

    #[test]
    fn streaming_mt_cancelled_then_reset_reusable() {
        use crate::cancel::CancelFlag;
        let settings = settings_for(None);
        let mut state = IncrementalMtState::new(
            &settings,
            3,
            Some(NonZeroU8::new(17).unwrap()),
            None,
            0,
            true,
            false,
        );
        let flag = Arc::new(CancelFlag::default());
        let first = fill_deterministic(512 * 1024);
        let mut dst = vec![0u8; 1 << 20];
        state
            .compress_stream2(&first, &mut dst, EndDirective::Continue, &flag)
            .unwrap();
        flag.cancel();
        assert_matches!(
            state.compress_stream2(&[], &mut dst, EndDirective::Continue, &flag),
            Err(e) if matches!(e, Error::Cancelled)
                && e.to_string() == "operation cancelled"
        );
        flag.reset();
        assert!(!flag.is_cancelled());
        let second = fill_deterministic(4096);
        let r = state
            .compress_stream2(&second, &mut dst, EndDirective::End, &flag)
            .unwrap();
        assert_eq!(r.remaining, 0);
        assert_eq!(decompress_golden(&dst[..r.produced], None), second);
    }
}
