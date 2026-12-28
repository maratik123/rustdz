use std::sync::{Arc, Mutex, MutexGuard};

#[cfg(not(feature = "parallel"))]
use crate::cancel::CancelCheck;
#[cfg(feature = "parallel")]
use crate::cancel::CancelFlag;
use crate::error::Error;
#[cfg(feature = "parallel")]
use crate::parallel::BlockExecutor;
#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(all(feature = "parallel", not(feature = "rayon")))]
use crate::parallel::SequentialExecutor;
use crate::workspace::CompressWorkspace;

#[cfg(feature = "parallel")]
use super::dispatch::compress_mt_parallel;
#[cfg(feature = "parallel")]
use super::jobs::build_mt_jobs;
#[cfg(feature = "parallel")]
use super::options::JOBSIZE_MIN;
use super::options::{MTOptions, compress_mt_single_job_with_workspace};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Per-job row hash-salt state, mirroring the C `CCtx` pool: each MT job
/// runs on its own `CCtx` (`ZSTDMT_compressionJob` borrows one from the
/// pool created once in `ZSTDMT_createCCtxPool`), and each
/// `compressBegin` advances that `CCtx`'s `hashSalt` from its previous
/// salt and accumulated entropy. Jobs are keyed by job index — distinct
/// concurrent jobs always use distinct entries, so no two jobs share a
/// slot; a reused pool (same `Compressor` across calls) advances each
/// job's entry from its previous frame instead of starting from zero.
pub(crate) struct MtSaltPool {
    states: Mutex<Vec<(u64, u32)>>,
}

impl MtSaltPool {
    pub(crate) const fn new() -> Self {
        Self {
            states: Mutex::new(Vec::new()),
        }
    }

    /// The `(hashSalt, hashSaltEntropy)` a job starts from: a fresh
    /// `CCtx` (zeroed) for a job index never seen, otherwise the state
    /// the previous frame left for this job.
    pub(crate) fn initial(&self, job_index: usize) -> (u64, u32) {
        let mut guard = lock(&self.states);
        while guard.len() <= job_index {
            guard.push((0, 0));
        }
        guard[job_index]
    }

    /// Records the `(hashSalt, hashSaltEntropy)` a job left after its
    /// `compressBegin` advance and its searches, for the next frame.
    pub(crate) fn store(&self, job_index: usize, state: (u64, u32)) {
        let mut guard = lock(&self.states);
        while guard.len() <= job_index {
            guard.push((0, 0));
        }
        guard[job_index] = state;
    }

    #[cfg(test)]
    pub(crate) fn states(&self) -> Vec<(u64, u32)> {
        lock(&self.states).clone()
    }
}

/// Sequential MT emission for tier-1/3 in non-`parallel` builds (and tier 1 in
/// every build): identical slicing, no executor. `salt_pool` is the
/// caller's persistent MT salt pool (a fresh pool starts every job at
/// a zeroed `CCtx`); `workspace` is the caller's persistent single-thread
/// workspace, reused for the `<= JOBSIZE_MIN` delegation so its row
/// hash-salt state advances across calls.
#[cfg(not(feature = "parallel"))]
pub(crate) fn mt_encode_with_pool(
    chunk: &[u8],
    opts: &MTOptions,
    _nb_workers: u32,
    cancel: impl CancelCheck + Copy,
    salt_pool: &Arc<MtSaltPool>,
    workspace: &mut CompressWorkspace,
) -> Result<Vec<u8>, Error> {
    compress_mt_single_job_with_workspace(chunk, opts, cancel, salt_pool, workspace)
}

#[cfg(not(feature = "parallel"))]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    cancel: impl CancelCheck + Copy,
) -> Result<Vec<u8>, Error> {
    let pool = Arc::new(MtSaltPool::new());
    let mut workspace = CompressWorkspace::new();
    mt_encode_with_pool(chunk, opts, nb_workers, cancel, &pool, &mut workspace)
}

#[cfg(feature = "parallel")]
fn default_executor() -> Arc<dyn BlockExecutor> {
    #[cfg(feature = "rayon")]
    return Arc::new(RayonExecutor);
    #[cfg(not(feature = "rayon"))]
    Arc::new(SequentialExecutor)
}

/// Encodes `chunk` through the MT path. `nb_workers == 1` always uses
/// sequential dispatch (byte-exact with the `-T1` fixtures); `nb_workers`
/// of 0 or > 1 uses the resolved executor (custom from `with_executor` when
/// set, else `RayonExecutor` under `rayon`, else `SequentialExecutor`) with
/// the same MT-slicing. `salt_pool` is the caller's persistent MT salt
/// pool (a fresh pool starts every job at a zeroed `CCtx`); `workspace`
/// is the caller's persistent single-thread workspace, reused for the
/// `<= JOBSIZE_MIN` delegation so its row hash-salt state advances.
#[cfg(feature = "parallel")]
pub(crate) fn mt_encode_with_pool(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    custom: Option<&Arc<dyn BlockExecutor>>,
    cancel: &Arc<CancelFlag>,
    salt_pool: &Arc<MtSaltPool>,
    workspace: &mut CompressWorkspace,
) -> Result<Vec<u8>, Error> {
    if nb_workers == 1 || chunk.len() <= JOBSIZE_MIN {
        return compress_mt_single_job_with_workspace(chunk, opts, cancel, salt_pool, workspace);
    }
    let custom_executor = custom.is_some();
    let executor = custom.map_or_else(default_executor, Clone::clone);
    let mut built = build_mt_jobs(chunk, opts)?;
    compress_mt_parallel(
        chunk,
        opts.level,
        &mut built,
        cancel,
        executor,
        custom_executor,
        salt_pool,
    )
}

#[cfg(feature = "parallel")]
pub(crate) fn mt_encode(
    chunk: &[u8],
    opts: &MTOptions,
    nb_workers: u32,
    custom: Option<&Arc<dyn BlockExecutor>>,
    cancel: &Arc<CancelFlag>,
) -> Result<Vec<u8>, Error> {
    let pool = Arc::new(MtSaltPool::new());
    let mut workspace = CompressWorkspace::new();
    mt_encode_with_pool(
        chunk,
        opts,
        nb_workers,
        custom,
        cancel,
        &pool,
        &mut workspace,
    )
}
