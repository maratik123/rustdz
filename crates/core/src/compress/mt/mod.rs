//! Multi-job MT path (Phase 6.8.3b).
//!
//! ZSTDMT-style single-frame compression. Inputs at or below the 512 KiB
//! job floor never engage the MT path in the C reference (`nbWorkers` is
//! forced to 0 and the output is produced by plain single-thread compression),
//! so this module reproduces that: such inputs go through the existing
//! single-thread frame encoder.
//!
//! Larger inputs are encoded as a multi-job MT stream (in-memory, sequential —
//! parallel dispatch is 6.8.4): the input is split into jobs of
//! `jobSize = 2^jobLog` where jobLog is `MAX(21, cycleLog(chainLog, strategy) + 3)`
//! under LDM (`ZSTDMT_computeTargetJobLog`) or `MAX(20, windowLog + 2)` otherwise
//! (capped by `ZSTDMT_JOBLOG_MAX`, floored at the overlap size —
//! `targetSectionSize >= targetPrefixSize`), each job re-encodes its chunk with
//! the tail `overlapSize = 2^ovLog` bytes of the previous job as the prefix
//! window (ovLog = `min(windowLog, jobLog - 2) - (9 - overlapLog_default)`
//! under LDM, else `windowLog - (9 - overlapLog_default)`), and every job emits
//! a flush block (`Last_Block = 0`) except the last one, which emits a
//! frame-ending block (`Last_Block = 1`). The frame header is written once for
//! the full chunk; checksum disabled by default (checksumFlag default is 0).
//!
//! Each job's chunk is encoded in 512 KiB sub-chunks (C reference worker:
//! 4 * `ZSTD_BLOCKSIZE_MAX`), producing a flush block at each sub-chunk boundary.

use std::num::NonZeroUsize;

mod dispatch;
mod encode;
mod jobs;
mod ldm;
mod options;
#[cfg(feature = "parallel")]
mod stream;
#[cfg(test)]
mod tests;

#[cfg(not(feature = "parallel"))]
pub(crate) use encode::mt_encode;
pub(crate) use encode::{MtSaltPool, mt_encode_with_pool};
pub use options::WorkerCountMode;
pub(crate) use options::{MTEncoderState, mt_opts_from_encoder, resolve_worker_count};
#[cfg(feature = "parallel")]
pub(crate) use stream::IncrementalMtState;

/// C reference worker frame chunk size (4 * `ZSTD_BLOCKSIZE_MAX`): sub-chunk
/// granularity for a job's block writes.
/// The `unwrap()` is const-evaluated: `4 * BLOCKSIZE_MAX` is nonzero by
/// construction, so a zero value would fail at compile time, not at runtime.
const SUB_CHUNK_SIZE: NonZeroUsize =
    NonZeroUsize::new(4 * (crate::compress::consts::BLOCKSIZE_MAX as usize)).unwrap();
