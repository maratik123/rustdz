//! Single-job MT path (Phase 6.8.3a).
//!
//! ZSTDMT-style single-frame compression. Inputs at or below the 512 KiB
//! job floor never engage the MT path in the C reference (`nbWorkers` is
//! forced to 0 and the output is produced by plain single-thread compression),
//! so this module reproduces that: such inputs go through the existing
//! single-thread frame encoder. Larger single-job inputs are encoded as one
//! job (`is_first == is_last == true`, no overlap) and are also byte-exact
//! against the single-thread path (the C reference does the same for
//! `srcSize == 512 KiB`).
//!
//! Multi-job overlap/flush stitching is 6.8.3b territory and not implemented.

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::parameters::Strategy;

use super::frame::encode_frame_with_window;

/// C reference `ZSTDMT_JOBSIZE_MIN`: explicit-size floor for jobSize.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
const JOBSIZE_MIN: usize = 512 * 1024;

/// C reference `ZSTDMT_JOBLOG_MAX` (64-bit): 1 GiB.
#[cfg(target_pointer_width = "64")]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
const JOBLOG_MAX: u32 = 30;
#[cfg(not(target_pointer_width = "64"))]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
const JOBLOG_MAX: u32 = 28; // 256 MiB on 32-bit

/// C reference `ZSTDMT_computeTargetJobLog` (non-LDM): `MAX(20, windowLog + 2)`,
/// capped by `ZSTDMT_JOBLOG_MAX`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
const fn target_job_log(window_log: i32) -> u32 {
    let log = window_log.saturating_add(2);
    let log = if log < 20 { 20 } else { log };
    if log.cast_unsigned() > JOBLOG_MAX {
        JOBLOG_MAX
    } else {
        log.cast_unsigned()
    }
}

/// C reference `ZSTDMT_computeTargetJobSize`: 2^jobLog (non-LDM, no LDM).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
pub(crate) const fn mt_job_size(window_log: i32) -> usize {
    1usize << target_job_log(window_log)
}

/// C reference `ZSTDMT_overlapLog_default` (strategy-dependent, no explicit override).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
pub(crate) const fn mt_overlap_log_default(strategy: Strategy) -> i32 {
    match strategy {
        Strategy::BtUltra2 => 9,
        Strategy::BtUltra | Strategy::BtOpt => 8,
        Strategy::BtLazy2 | Strategy::Lazy2 => 7,
        _ => 6,
    }
}

/// C reference `ZSTDMT_computeOverlapSize` (non-LDM): `windowSize >> (9 - overlapLog)`.
/// Returns 0 when overlapRLog >= 8 (C: ovLog = 0) or windowLog - overlapRLog <= 0.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.3b multi-job path and 6.8.4 routing — consumed there, not yet by callers"
    )
)]
pub(crate) const fn mt_overlap_size(window_log: i32, strategy: Strategy) -> usize {
    let overlap_log = mt_overlap_log_default(strategy);
    let overlap_r_log = 9 - overlap_log;
    if overlap_r_log >= 8 {
        return 0;
    }
    let ov_log = window_log - overlap_r_log;
    if ov_log <= 0 {
        return 0;
    }
    1usize << ov_log.cast_unsigned()
}

/// Encodes `chunk` as a single-frame MT job.
///
/// `window_log <= 0` selects the C default. For inputs at or below the 512 KiB
/// job floor (`<= JOBSIZE_MIN`) this delegates verbatim to the plain single-thread
/// path (as in the C reference: nbWorkers is set to 0 and MT never engages).
/// Inputs larger than the job size are rejected with `Error::InvalidArgument`
/// because multi-job slicing is not implemented yet (6.8.3b).
///
/// # Errors
///
/// Returns `Error::InvalidArgument` if the chunk exceeds the computed job size.
/// Returns the underlying encoder error.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "public surface for 6.8.4 multithread routing — wired in there, not yet by callers"
    )
)]
pub(crate) fn compress_mt_single_job(
    chunk: &[u8],
    window_log: i32,
    level: i32,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    if chunk.len() <= JOBSIZE_MIN {
        return encode_frame_with_window(chunk, false, level, window_log.cast_unsigned(), cancel);
    }
    let job_size = mt_job_size(window_log);
    if chunk.len() > job_size {
        return Err(Error::InvalidArgument(
            "mt single-job: chunk exceeds job size (multi-job not implemented, 6.8.3b)",
        ));
    }
    // Single-job regime: is_first == is_last == true, no overlap, frame written
    // once with the content size in the header and the checksum at the end.
    encode_frame_with_window(chunk, false, level, window_log.cast_unsigned(), cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::parity_fixtures::fill_deterministic;
    use crate::compress::parity_fixtures::fill_deterministic_with;
    use rand_core::SeedableRng;
    use rand_xoshiro::SplitMix64;

    fn mt_fixture_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/mt")
            .join(name)
    }

    #[test]
    fn empty_frame_byte_exact() {
        let golden = std::fs::read(mt_fixture_path("mt-empty-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&[], 17, 3, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn small_frame_byte_exact() {
        // Small fixture: 100 KiB, generated as the first deterministic fill
        // in a fresh 0x5EED PRNG.
        let data = fill_deterministic(100 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-small-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 3, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn single_job_frame_byte_exact() {
        // Single-job fixture: 512 KiB, generated as the second deterministic
        // fill in a shared PRNG that already advanced over the small fixture
        // (see tests/data/scripts/generate-mt.sh).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let data = fill_deterministic_with(&mut rng, 512 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-single-job-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 3, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn job_size_and_overlap_log_values() {
        assert_eq!(mt_job_size(17), 1 << 20);
        assert_eq!(mt_job_size(21), 1 << 23);
        assert_eq!(mt_overlap_log_default(Strategy::Fast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::DFast), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy), 6);
        assert_eq!(mt_overlap_log_default(Strategy::Lazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtLazy2), 7);
        assert_eq!(mt_overlap_log_default(Strategy::BtOpt), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra), 8);
        assert_eq!(mt_overlap_log_default(Strategy::BtUltra2), 9);
        assert_eq!(mt_overlap_size(17, Strategy::Fast), 1 << (17 - 3));
        assert_eq!(mt_overlap_size(17, Strategy::BtUltra2), 1 << 17);
    }
}
