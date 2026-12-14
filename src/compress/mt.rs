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
//! `jobSize = 2^max(20, windowLog + 2)` (capped by `ZSTDMT_JOBLOG_MAX`, floored
//! at the overlap size — `ZSTDMT_computeTargetJobLog` + `targetSectionSize >=
//! targetPrefixSize`, non-LDM), each job re-encodes its chunk with the tail
//! `overlapSize = windowSize >> (9 - overlapLog_default)` bytes of the
//! previous job as the prefix window, and every job emits a flush block
//! (Last_Block = 0) except the last one, which emits a frame-ending block
//! (Last_Block = 1). The frame header is written once for the full chunk;
//! checksum/disabled for these fixtures (checksumFlag default is 0).
//!
//! Each job's chunk is encoded in 512 KiB sub-chunks (C reference worker:
//! 4 * ZSTD_BLOCKSIZE_MAX), producing a flush block at each sub-chunk boundary.

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;

use super::frame::{encode_frame_with_window, encode_job_blocks};
use super::params::params_for_level_with_window;

/// C reference `ZSTDMT_JOBSIZE_MIN`: explicit-size floor for jobSize.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
const JOBSIZE_MIN: usize = 512 * 1024;

/// C reference `ZSTDMT_JOBLOG_MAX` (64-bit): 1 GiB.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
#[cfg(target_pointer_width = "64")]
const JOBLOG_MAX: u32 = 30;
#[cfg(not(target_pointer_width = "64"))]
const JOBLOG_MAX: u32 = 28; // 256 MiB on 32-bit

/// C reference `ZSTDMT_computeTargetJobLog` (non-LDM): `MAX(20, windowLog + 2)`,
/// capped by `ZSTDMT_JOBLOG_MAX`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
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
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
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
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
const fn mt_overlap_log_default(strategy: Strategy) -> i32 {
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
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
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

/// C reference worker frame chunk size (4 * ZSTD_BLOCKSIZE_MAX): sub-chunk
/// granularity for a job's block writes.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
const SUB_CHUNK_SIZE: usize = 4 * 131_072;

/// Encodes `chunk` as a single-frame MT job.
///
/// `window_log <= 0` selects the C default. For inputs at or below the 512 KiB
/// job floor (`<= JOBSIZE_MIN`) this delegates verbatim to the plain single-thread
/// path (as in the C reference: nbWorkers is set to 0 and MT never engages).
///
/// # Errors
///
/// Returns the underlying encoder error.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
pub(crate) fn compress_mt_single_job(
    chunk: &[u8],
    window_log: i32,
    level: i32,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    // window_log <= 0 selects the C default.
    let window_log = window_log.max(0);
    if chunk.len() <= JOBSIZE_MIN {
        return encode_frame_with_window(chunk, false, level, window_log.cast_unsigned(), cancel);
    }
    multi_job_compress(chunk, window_log, level, cancel)
}

/// MT multi-job path (in-memory, sequential).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "scaffold for 6.8.4 multithread routing — consumed in tests only (6.8.3b)"
    )
)]
fn multi_job_compress(
    chunk: &[u8],
    window_log: i32,
    level: i32,
    cancel: &CancelFlag,
) -> Result<Vec<u8>, Error> {
    let total = chunk.len();
    let params = params_for_level_with_window(level, total, window_log.cast_unsigned())?;
    let strategy = params.strategy;
    let window_log_eff = params.window_log;
    // Job geometry (non-LDM) and overlap sizing.
    let overlap_size = mt_overlap_size(i32::try_from(window_log_eff).unwrap_or(0), strategy);
    let job_size = mt_job_size(i32::try_from(window_log_eff).unwrap_or(0)).max(overlap_size);

    // Job boundaries (first job starts at 0 with empty prefix; later jobs
    // carry the overlap tail of the previous job as history).
    let mut jobs: Vec<(usize, usize)> = Vec::new(); // (offset, len)
    let mut offset = 0usize;
    while offset < total {
        let len = job_size.min(total - offset);
        jobs.push((offset, len));
        offset += len;
    }

    // Frame header (written once, for the full chunk).
    let window_size = 1u64 << params.window_log;
    let single_segment = window_size >= total as u64;
    let header = FrameHeader {
        window_size: if single_segment {
            total as u64
        } else {
            window_size
        },
        single_segment,
        checksum: false,
        content_size: Some(total as u64),
        dict_id: None,
    };

    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC);
    write_header(&header, &mut out)?;

    let n_jobs = jobs.len();
    for (i, &(offset, len)) in jobs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let job_chunk = &chunk[offset..offset + len];
        let prefix = if i == 0 {
            &[]
        } else {
            &chunk[offset.saturating_sub(overlap_size)..offset]
        };
        let blocks = encode_job_blocks(
            job_chunk,
            prefix,
            level,
            window_log.cast_unsigned(),
            Some(SUB_CHUNK_SIZE),
            i == n_jobs - 1,
            cancel,
        )?;
        out.extend_from_slice(&blocks);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::parity_fixtures::{fill_text2, fill_deterministic, fill_deterministic_with};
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
    fn multi_job_l3_frame_byte_exact() {
        // Multi-job fixture: 1536 KiB, generated after the small+single fills
        // (see tests/data/scripts/generate-mt.sh order: small, single, l3, text, l1, l19).
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 3, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn multi_job_l1_frame_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l1-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 1, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn multi_job_l19_frame_byte_exact() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let _l1 = fill_deterministic_with(&mut rng, 1536 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-multi-job-l19-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 19, CancelFlag::NEVER).unwrap();
        assert_eq!(ours, golden);
    }

    #[test]
    fn text_2mb_frame_byte_exact() {
        // Text fixture: 2 MiB, generated via fill_text2 (no PRNG consumption).
        let data = fill_text2(2 * 1024 * 1024);
        let golden = std::fs::read(mt_fixture_path("mt-text-l3-2mb-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 0, 3, CancelFlag::NEVER).unwrap();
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

#[cfg(test)]
mod debug_tests {
    use super::*;
    use crate::compress::parity_fixtures::{fill_deterministic_with};
    use rand_core::SeedableRng;
    use rand_xoshiro::SplitMix64;

    #[test]
    fn debug_multi_job_l3() {
        let mut rng = SplitMix64::seed_from_u64(0x5EED);
        let _small = fill_deterministic_with(&mut rng, 100 * 1024);
        let _single = fill_deterministic_with(&mut rng, 512 * 1024);
        let data = fill_deterministic_with(&mut rng, 1536 * 1024);
        let golden = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/mt/mt-multi-job-l3-w17-t1.zst")).unwrap();
        let ours = compress_mt_single_job(&data, 17, 3, CancelFlag::NEVER).unwrap();
        std::fs::write("/tmp/opencode/ours.bin", &ours).unwrap();
        std::fs::write("/tmp/opencode/golden.bin", &golden).unwrap();
        println!("ours len: {}, golden len: {}", ours.len(), golden.len());
        let mut n = 0;
        for i in 0..ours.len().min(golden.len()) {
            if ours[i] != golden[i] {
                println!("first diff at {}: ours={:02x} golden={:02x}", i, ours[i], golden[i]);
                break;
            }
        }
        // Dump job sizes by inspecting our job outputs
        let total = data.len();
        let params = params_for_level_with_window(3, total, 17).unwrap();
        println!("strategy={:?} window_log={}", params.strategy, params.window_log);
        let overlap = mt_overlap_size(params.window_log as i32, params.strategy);
        println!("overlap_size={}", overlap);
        let job_size = mt_job_size(params.window_log as i32).max(overlap);
        println!("job_size={}", job_size);
        let _ = n;
        for job_i in 0..2 {
            let offset = job_i * job_size;
            let end = (offset + job_size).min(total);
            let chunk = &data[offset..end];
            let prefix = if job_i == 0 { &[][..] } else { &data[offset-overlap..offset] };
            let blocks = crate::compress::frame::encode_job_blocks(chunk, prefix, 3, 17, Some(524288), job_i == 1, CancelFlag::NEVER).unwrap();
            println!("job {}: chunk.len={} prefix.len={} bytes={}", job_i, chunk.len(), prefix.len(), blocks.len());
        }
    }
}
