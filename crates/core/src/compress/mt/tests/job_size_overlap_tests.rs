use super::super::encode::MtSaltPool;
use super::super::jobs::build_mt_jobs;
use super::super::options::{MTOptions, compress_mt_single_job, mt_overlap_size};
use crate::cancel::NeverCancelled;
use crate::compress::parity_fixtures::fill_deterministic_with;
use crate::parameters::Strategy;
use rand_core::SeedableRng;
use rand_xoshiro::SplitMix64;
use std::num::NonZeroU8;
use std::sync::Arc;

fn opts_with(job_size: usize, overlap_log: i32) -> MTOptions {
    MTOptions {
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
        job_size: Some(job_size),
        overlap_log: Some(overlap_log),
        dictionary: None,
        enable_ldm: None,
        max_block_size: 0,
    }
}

#[test]
fn explicit_job_size_clamps_to_min_and_max() {
    let chunk = vec![0x42u8; 3 * 1024 * 1024];
    let lo_opts = opts_with(1, 0);
    let built_lo = build_mt_jobs(&chunk, &lo_opts).unwrap();
    // clamped to 512 KiB -> 6 jobs of 512 KiB
    assert_eq!(built_lo.jobs.len(), 6);
    assert!(built_lo.jobs.iter().all(|&(_, len)| len <= 512 * 1024));
    let hi_opts = opts_with(1024 * 1024 * 1024, 0);
    let built_hi = build_mt_jobs(&chunk, &hi_opts).unwrap();
    // clamped to 1 GiB; chunk fits in one job
    assert_eq!(built_hi.jobs.len(), 1);
}

#[test]
fn explicit_job_size_never_below_overlap_size() {
    let chunk = vec![0x42u8; 3 * 1024 * 1024];
    // 512 KiB requested; default overlap under LDM geometry is 2^14 = 16 KiB
    // (DFast/window 17: max_window = min(17, 20-2)=17; ov_log = 17 - 3 = 14).
    let lo_opts2 = opts_with(512 * 1024, 0);
    let built = build_mt_jobs(&chunk, &lo_opts2).unwrap();
    assert!(built.jobs.iter().all(|&(_, len)| len <= 512 * 1024));
    assert!(built.overlap_size <= 512 * 1024);
}

#[test]
fn overlap_log_override_zero_falls_back_to_default() {
    let default = mt_overlap_size(17, Strategy::DFast, false, 20, None);
    let zero = mt_overlap_size(17, Strategy::DFast, false, 20, Some(0));
    assert_eq!(default, zero);
}

#[test]
fn overlap_log_override_clamped_to_0_and_9() {
    // clamp 100 -> 9 -> overlap = 1<<17 (window 17)
    assert_eq!(
        mt_overlap_size(17, Strategy::DFast, false, 20, Some(100)),
        1 << 17
    );
    // clamp 1 -> overlap_r_log = 8 -> 0 (C: ov_log <= 0 case)
    assert_eq!(mt_overlap_size(17, Strategy::DFast, false, 20, Some(1)), 0);
    // clamp 2 -> ov_log = 17 - 7 = 10
    assert_eq!(
        mt_overlap_size(17, Strategy::DFast, false, 20, Some(2)),
        1 << 10
    );
}

#[test]
fn explicit_job_size_compress_is_deterministic() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 1536 * 1024);
    let chunk = fill_deterministic_with(&mut rng, 1536 * 1024);
    let ours1 = compress_mt_single_job(
        &chunk,
        &opts_with(1024 * 1024, 0),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    let ours2 = compress_mt_single_job(
        &chunk,
        &opts_with(1024 * 1024, 0),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours1, ours2);
    let decoded = crate::bulk::decompress(&ours1, chunk.len()).unwrap();
    assert_eq!(decoded, chunk);
}

#[test]
fn default_output_matches_explicit_zero_job_size() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let chunk = fill_deterministic_with(&mut rng, 1536 * 1024);
    let mut default_opts = opts_with(0, 0);
    default_opts.job_size = None;
    default_opts.overlap_log = None;
    let explicit_zero = compress_mt_single_job(
        &chunk,
        &opts_with(0, 0),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    let default = compress_mt_single_job(
        &chunk,
        &default_opts,
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(explicit_zero, default);
}
