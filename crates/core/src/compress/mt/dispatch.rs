#[cfg(feature = "parallel")]
use std::num::{NonZeroU8, NonZeroU32};
#[cfg(feature = "parallel")]
use std::sync::Arc;

#[cfg(feature = "parallel")]
use crate::cancel::CancelFlag;
#[cfg(feature = "parallel")]
use crate::compress::frame::{JobBlocksInput, encode_job_blocks_into_out};
#[cfg(feature = "parallel")]
use crate::compress::params::MinMatch;
#[cfg(feature = "parallel")]
use crate::error::Error;
#[cfg(feature = "parallel")]
use crate::parallel::BlockExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;
#[cfg(feature = "parallel")]
use crate::parameters::Strategy;

#[cfg(feature = "parallel")]
use super::SUB_CHUNK_SIZE;
#[cfg(feature = "parallel")]
use super::encode::MtSaltPool;
#[cfg(feature = "parallel")]
use super::jobs::BuiltJobs;

/// MT dispatch via a worker executor (`parallel` feature). Jobs are dispatched
/// in order and their outputs are assembled in the same order; the frame header
/// is built once up front. `nb_workers == 1` never takes this path (tier 1 is
/// byte-exact sequential); tier 3 uses it with the resolved executor.
///
/// State: `Idle -> Built` (caller built `BuiltJobs`) `-> Dispatching`
/// (dispatch loop, no assembly yet) `-> Assembled -> Idle` on success, or
/// `-> Abandoning` (stop dispatching, [`abandon_dispatched`] joins every
/// dispatched handle to `Ready` and releases its slot, discarding outputs)
/// `-> Idle` on cancel/error. The next call rebuilds `BuiltJobs` from
/// scratch; there is no separate Ok-returning reset — the cancelled call
/// itself returns `Err(Error::Cancelled)` (or the first non-cancel job
/// error), mirroring C `ZSTDMT_waitForPendingJobs` + session reset.
#[cfg(feature = "parallel")]
pub(super) fn compress_mt_parallel(
    chunk: &[u8],
    level: i32,
    built: &mut BuiltJobs,
    cancel: &Arc<CancelFlag>,
    executor: Arc<dyn BlockExecutor>,
    custom_executor: bool,
    salt_pool: &Arc<MtSaltPool>,
) -> Result<Vec<u8>, Error> {
    let jobs = built.jobs.clone();
    let n_jobs = jobs.len();
    // Fresh flag for this temporary ring: its Drop cancels its own flag, not
    // the caller's long-lived one (reused across frames by stream Encoders).
    // Jobs still check `cancel` via their `cancel_arc`.
    let ring = RingBuffer::with_cancel_flag(executor, Arc::default());
    let mut handles: Vec<usize> = Vec::with_capacity(n_jobs);
    // Custom executors may run the job later on spawned threads, so jobs must
    // own their captured data (one Arc<[u8]> per frame; jobs share it).
    // The default executors run jobs synchronously inside the call, so jobs
    // there borrow the source bytes directly (no input-byte copies).
    let owned = custom_executor.then(|| Arc::<[u8]>::from(chunk));
    let owned_dict = if custom_executor {
        built.dictionary.map(Arc::<[u8]>::from)
    } else {
        None
    };
    for (i, &(offset, len)) in jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(abandon_dispatched(&ring, &handles));
        }
        let Some(handle) = ring.wait_free_slot_sync() else {
            // Ring-flag claim failure (full ring vs cancelled is still
            // conflated in `wait_free_slot_sync` — B.6.2 gap, recorded in
            // docs/14): join what was dispatched before returning.
            return Err(abandon_dispatched(&ring, &handles));
        };
        let spec = MtJobSpec {
            ctx: JobDispatch {
                level,
                window_log: built.window_log_eff,
                strategy: built.strategy,
                target_cblock_size: built.target_cblock_size,
                hash_log: built.hash_log,
                chain_log: built.chain_log,
                search_log: built.search_log,
                min_match: built.min_match,
                target_length: built.target_length,
                ldm_hash_log: built.ldm_hash_log,
                ldm_bucket_size_log: built.ldm_bucket_size_log,
                ldm_min_match: built.ldm_min_match,
                ldm_hash_rate_log: built.ldm_hash_rate_log,
                max_block_size: built.max_block_size,
                job_last: i == n_jobs - 1,
                job_first: i == 0,
                cancel_arc: Arc::clone(cancel),
                owned_chunk: owned.as_ref().map(Arc::clone),
                owned_dict: owned_dict.as_ref().map(Arc::clone),
            },
            index: i,
            offset,
            len,
        };
        dispatch_mt_job(&ring, handle, spec, built, chunk, salt_pool);
        handles.push(handle);
    }
    assemble_mt_output(built, &ring, &handles, chunk)
}

/// Abandon dispatched jobs: join every handle to `Ready` (unconditionally,
/// ignoring the ring's own flag), release every slot, discard outputs, and
/// return the first non-`Cancelled` job error in dispatch order, else
/// `Error::Cancelled`. Mirrors C `ZSTDMT_waitForPendingJobs` +
/// `ZSTDMT_releaseAllJobResources`: workers are never interrupted mid-job,
/// only finished jobs are joined and discarded. Salt stores inside job
/// closures stay Ok-only, so a job that finished before the signal may
/// store — race-dependent, as in C.
#[cfg(feature = "parallel")]
pub(crate) fn abandon_dispatched(ring: &RingBuffer, handles: &[usize]) -> Error {
    let mut first_non_cancel: Option<Error> = None;
    for &handle in handles {
        match ring.wait_ready_join(handle) {
            Ok(bytes) => drop(bytes),
            Err(Error::Cancelled) => {}
            Err(e) => {
                if first_non_cancel.is_none() {
                    first_non_cancel = Some(e);
                }
            }
        }
        ring.release_slot(handle);
    }
    first_non_cancel.unwrap_or(Error::Cancelled)
}

/// Dispatches one MT job on a claimed ring slot. Custom executors may run
/// the job later on spawned threads, so owned data is `Arc`-cloned; the
/// default executors run jobs synchronously, so they borrow the source
/// bytes directly (no input-byte copies).
#[cfg(feature = "parallel")]
fn dispatch_mt_job(
    ring: &RingBuffer,
    handle: usize,
    spec: MtJobSpec,
    built: &mut BuiltJobs,
    chunk: &[u8],
    salt_pool: &Arc<MtSaltPool>,
) {
    let (ctx, i, offset, len) = (spec.ctx, spec.index, spec.offset, spec.len);
    if let Some(owned_chunk) = ctx.owned_chunk.clone() {
        let prefix_len = if i == 0 {
            0
        } else {
            built.overlap_size.min(offset)
        };
        let owned_dict_inner = ctx.owned_dict.clone();
        let owned_seqs = built.serial_ldm.get(i).cloned();
        let salt_pool = Arc::clone(salt_pool);
        ring.dispatch_pooled(handle, move |workspace, _, out| {
            let job_chunk = &owned_chunk[offset..offset + len];
            let prefix = if i == 0 {
                owned_dict_inner.as_deref().unwrap_or(&[][..])
            } else {
                &owned_chunk[offset - prefix_len..offset]
            };
            let mut owned_seqs = owned_seqs;
            let (row_hash_salt, row_hash_salt_entropy) = salt_pool.initial(i);
            let result = encode_job_blocks_into_out(
                job_blocks_input(
                    &ctx,
                    job_chunk,
                    prefix,
                    owned_seqs.as_mut(),
                    row_hash_salt,
                    row_hash_salt_entropy,
                ),
                workspace,
                out,
            );
            if result.is_ok() {
                salt_pool.store(
                    i,
                    (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
                );
            }
            result
        });
    } else {
        let job_chunk = &chunk[offset..offset + len];
        let prefix = if i == 0 {
            built.dictionary.unwrap_or(&[][..])
        } else {
            &chunk[offset.saturating_sub(built.overlap_size)..offset]
        };
        let scoped_seqs = if built.serial_ldm.is_empty() {
            None
        } else {
            Some(&mut built.serial_ldm[i])
        };
        let salt_pool = Arc::clone(salt_pool);
        ring.dispatch_pooled_scoped(handle, move |workspace, _, out| {
            let (row_hash_salt, row_hash_salt_entropy) = salt_pool.initial(i);
            let result = encode_job_blocks_into_out(
                job_blocks_input(
                    &ctx,
                    job_chunk,
                    prefix,
                    scoped_seqs,
                    row_hash_salt,
                    row_hash_salt_entropy,
                ),
                workspace,
                out,
            );
            if result.is_ok() {
                salt_pool.store(
                    i,
                    (workspace.row_hash_salt, workspace.row_hash_salt_entropy),
                );
            }
            result
        });
    }
}

/// Assembles the full MT output: copies the pre-built header, concatenates the
/// job outputs in dispatch order, then appends the checksum.
#[cfg(feature = "parallel")]
fn assemble_mt_output(
    built: &BuiltJobs,
    ring: &RingBuffer,
    handles: &[usize],
    chunk: &[u8],
) -> Result<Vec<u8>, Error> {
    let mut out = built.header_bytes.clone();
    for (pos, &handle) in handles.iter().enumerate() {
        match ring.wait_ready_sync(handle) {
            Ok(bytes) => {
                out.extend_from_slice(&bytes);
                drop(bytes);
                ring.release_slot(handle);
            }
            Err(e) => {
                // The ring flag is fresh (only `Drop` cancels it), so an
                // error here is a `Ready` job result: release this slot,
                // then join and release the remaining dispatched handles
                // before propagating the first non-cancel error.
                ring.release_slot(handle);
                let abandon_err = abandon_dispatched(ring, &handles[pos + 1..]);
                return Err(if matches!(e, Error::Cancelled) {
                    abandon_err
                } else {
                    e
                });
            }
        }
    }
    if built.checksum {
        crate::format::checksum::write_checksum(crate::format::checksum::checksum(chunk), &mut out);
    }
    Ok(out)
}

/// Scalar job context shared by the owned/scoped dispatch branches, so the
/// per-branch closures capture a single moveable value instead of ~10 fields.
#[cfg(feature = "parallel")]
struct JobDispatch {
    level: i32,
    window_log: NonZeroU8,
    strategy: Option<Strategy>,
    target_cblock_size: Option<NonZeroU32>,
    hash_log: Option<NonZeroU8>,
    chain_log: Option<NonZeroU8>,
    search_log: Option<NonZeroU8>,
    min_match: Option<MinMatch>,
    target_length: Option<u32>,
    ldm_hash_log: Option<NonZeroU8>,
    ldm_bucket_size_log: Option<NonZeroU8>,
    ldm_min_match: Option<u32>,
    ldm_hash_rate_log: Option<NonZeroU8>,
    max_block_size: u32,
    job_last: bool,
    job_first: bool,
    cancel_arc: Arc<CancelFlag>,
    /// Owned frame data for custom executors (run later on spawned
    /// threads); `None` for the synchronous default executors.
    owned_chunk: Option<Arc<[u8]>>,
    owned_dict: Option<Arc<[u8]>>,
}

/// One dispatched MT job: its context plus its position in the frame.
#[cfg(feature = "parallel")]
struct MtJobSpec {
    ctx: JobDispatch,
    index: usize,
    offset: usize,
    len: usize,
}

#[cfg(feature = "parallel")]
const fn job_blocks_input<'a>(
    ctx: &'a JobDispatch,
    data: &'a [u8],
    prefix: &'a [u8],
    external_seqs: Option<&'a mut crate::compress::ldm::RawSeqStore>,
    row_hash_salt: u64,
    row_hash_salt_entropy: u32,
) -> JobBlocksInput<'a, &'a Arc<CancelFlag>> {
    JobBlocksInput {
        data,
        prefix,
        level: ctx.level,
        window_log: Some(ctx.window_log),
        sub_chunk_size: Some(SUB_CHUNK_SIZE),
        job_last: ctx.job_last,
        job_first: ctx.job_first,
        cancel: &ctx.cancel_arc,
        strategy: ctx.strategy,
        target_cblock_size: ctx.target_cblock_size,
        hash_log: ctx.hash_log,
        chain_log: ctx.chain_log,
        search_log: ctx.search_log,
        min_match: ctx.min_match,
        target_length: ctx.target_length,
        ldm_hash_log: ctx.ldm_hash_log,
        ldm_bucket_size_log: ctx.ldm_bucket_size_log,
        ldm_min_match: ctx.ldm_min_match,
        ldm_hash_rate_log: ctx.ldm_hash_rate_log,
        max_block_size: ctx.max_block_size,
        external_seqs,
        row_hash_salt,
        row_hash_salt_entropy,
    }
}

#[cfg(all(feature = "parallel", test))]
mod tests {
    use super::super::jobs::build_mt_jobs;
    use super::super::options::MTOptions;
    use super::*;
    use crate::compress::parity_fixtures::fill_deterministic;
    use crate::parallel::SequentialExecutor;
    use std::num::NonZeroU8;

    fn dispatch_result(ring: &RingBuffer, result: Result<(), Error>) -> usize {
        let Some(idx) = ring.wait_free_slot_sync() else {
            unreachable!("fresh ring has a free slot");
        };
        ring.dispatch_pooled(idx, move |_, _, _| result);
        idx
    }

    #[test]
    fn abandon_empty_handles_returns_cancelled() {
        let ring = RingBuffer::new(Arc::new(SequentialExecutor));
        assert!(matches!(abandon_dispatched(&ring, &[]), Error::Cancelled));
        assert!(ring.all_slots_free());
    }

    #[test]
    fn abandon_cancel_only_joins_all_and_releases_slots() {
        let ring = RingBuffer::new(Arc::new(SequentialExecutor));
        let handles = vec![
            dispatch_result(&ring, Ok(())),
            dispatch_result(&ring, Err(Error::Cancelled)),
            dispatch_result(&ring, Ok(())),
        ];
        assert!(matches!(
            abandon_dispatched(&ring, &handles),
            Error::Cancelled
        ));
        assert!(ring.all_slots_free());
    }

    #[test]
    fn abandon_all_ok_discards_outputs_and_returns_cancelled() {
        let ring = RingBuffer::new(Arc::new(SequentialExecutor));
        let handles = vec![
            dispatch_result(&ring, Ok(())),
            dispatch_result(&ring, Ok(())),
        ];
        assert!(matches!(
            abandon_dispatched(&ring, &handles),
            Error::Cancelled
        ));
        assert!(ring.all_slots_free());
    }

    #[test]
    fn abandon_propagates_first_non_cancel_error_after_joining_rest() {
        let ring = RingBuffer::new(Arc::new(SequentialExecutor));
        let handles = vec![
            dispatch_result(&ring, Err(Error::InvalidState)),
            dispatch_result(&ring, Err(Error::Cancelled)),
            dispatch_result(&ring, Ok(())),
        ];
        assert!(matches!(
            abandon_dispatched(&ring, &handles),
            Error::InvalidState
        ));
        assert!(ring.all_slots_free());

        let ring2 = RingBuffer::new(Arc::new(SequentialExecutor));
        let handles2 = vec![
            dispatch_result(&ring2, Err(Error::Cancelled)),
            dispatch_result(&ring2, Err(Error::InvalidBlock)),
            dispatch_result(&ring2, Err(Error::InvalidState)),
        ];
        assert!(matches!(
            abandon_dispatched(&ring2, &handles2),
            Error::InvalidBlock
        ));
        assert!(ring2.all_slots_free());
    }

    #[test]
    fn abandon_then_ring_is_reusable() {
        let ring = RingBuffer::new(Arc::new(SequentialExecutor));
        let handles = vec![
            dispatch_result(&ring, Ok(())),
            dispatch_result(&ring, Err(Error::Cancelled)),
        ];
        assert!(matches!(
            abandon_dispatched(&ring, &handles),
            Error::Cancelled
        ));
        assert!(ring.all_slots_free());

        let idx = ring.wait_free_slot_sync().expect("free slot after abandon");
        ring.dispatch_pooled(idx, |_, _, out| {
            out.extend_from_slice(&[1u8, 2, 3]);
            Ok(())
        });
        let bytes = ring.wait_ready_sync(idx).expect("ready after abandon");
        assert_eq!(&*bytes, &[1u8, 2, 3]);
        drop(bytes);
        ring.release_slot(idx);
        assert!(ring.all_slots_free());
    }

    #[test]
    fn compress_mt_parallel_pre_cancelled_dispatches_nothing_then_fresh_call_succeeds() {
        let chunk = fill_deterministic(1024 * 1024);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: Some(512 * 1024),
            overlap_log: None,
            dictionary: None,
            enable_ldm: Some(false),
            max_block_size: 0,
        };
        let salt_pool = Arc::new(MtSaltPool::new());
        let cancelled = Arc::new(CancelFlag::default());
        cancelled.cancel();
        let mut built = build_mt_jobs(&chunk, &opts).unwrap();
        assert_eq!(built.jobs.len(), 2);
        let executor: Arc<dyn BlockExecutor> = Arc::new(SequentialExecutor);
        let result = compress_mt_parallel(
            &chunk,
            3,
            &mut built,
            &cancelled,
            Arc::clone(&executor),
            false,
            &salt_pool,
        );
        assert!(matches!(result, Err(Error::Cancelled)));
        // Salt is stored only on Ok: a pre-cancelled dispatch stores nothing.
        assert_eq!(salt_pool.states(), Vec::<(u64, u32)>::new());

        // Next call rebuilds BuiltJobs from scratch (Idle -> Built) and succeeds.
        let fresh = Arc::new(CancelFlag::default());
        let mut rebuilt = build_mt_jobs(&chunk, &opts).unwrap();
        let out =
            compress_mt_parallel(&chunk, 3, &mut rebuilt, &fresh, executor, false, &salt_pool)
                .unwrap();
        assert_eq!(crate::bulk::decompress(&out, chunk.len()).unwrap(), chunk);
        assert_eq!(salt_pool.states().len(), 2);
    }

    #[test]
    fn compress_mt_parallel_max_block_size_4096_caps_blocks() {
        let chunk = fill_deterministic(1024 * 1024);
        let opts = MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: Some(512 * 1024),
            overlap_log: None,
            dictionary: None,
            enable_ldm: Some(false),
            max_block_size: 4096,
        };
        let salt_pool = Arc::new(MtSaltPool::new());
        let fresh = Arc::new(CancelFlag::default());
        let mut built = build_mt_jobs(&chunk, &opts).unwrap();
        assert_eq!(built.max_block_size, 4096);
        let executor: Arc<dyn BlockExecutor> = Arc::new(SequentialExecutor);
        let out = compress_mt_parallel(&chunk, 3, &mut built, &fresh, executor, false, &salt_pool)
            .unwrap();
        // Regenerated-size cap: a capped eager decoder must accept this frame.
        let mut d = crate::bulk::Decompressor::new().unwrap();
        d.set_parameter(crate::parameters::DParameter::MaxBlockSize(4096))
            .unwrap();
        assert_eq!(d.decompress(&out, chunk.len()).unwrap(), chunk);
    }
}
