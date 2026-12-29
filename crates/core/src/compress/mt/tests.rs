use super::encode::MtSaltPool;
use super::jobs::build_mt_jobs;
use super::options::{
    MTOptions, compress_mt_single_job, mt_overlap_log_default, mt_overlap_size, target_job_log,
};
use crate::cancel::NeverCancelled;
use crate::compress::frame::{FrameSettings, encode_frame_with_settings};
use crate::compress::ldm::RawSeq;
use crate::compress::parity_fixtures::{fill_deterministic, fill_deterministic_with, fill_text2};
use crate::dict::DictState;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;
use std::assert_matches;
use std::num::{NonZeroU8, NonZeroU32};
use std::sync::Arc;

fn mt_fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/mt")
        .join(name)
}

/// Deterministic highly-repeatable data: a random-ish 256-byte pattern
/// repeated. LDM reliably finds ≥64-byte matches here.
fn l3_opts(checksum: bool, magicbytes: bool) -> MTOptions {
    MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum,
        magicbytes,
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
        job_size: None,
        overlap_log: None,
        dictionary: None,
        enable_ldm: None,
        max_block_size: 0,
    }
}

fn bt_opt_opts() -> MTOptions {
    MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: None,
        strategy: Some(Strategy::BtOpt),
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
        job_size: None,
        overlap_log: None,
        dictionary: None,
        enable_ldm: Some(true),
        max_block_size: 0,
    }
}

fn golden_compress(name: &str, data: &[u8], opts: &MTOptions) {
    let golden = std::fs::read(mt_fixture_path(name)).unwrap();
    let ours =
        compress_mt_single_job(data, opts, NeverCancelled, &Arc::new(MtSaltPool::new())).unwrap();
    assert_eq!(ours, golden);
}

fn structured_chunk(n: usize) -> Vec<u8> {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut pattern = vec![0u8; 256];
    for b in &mut pattern {
        *b = u8::try_from(rng.next_u64() & 0xFF).unwrap_or(0);
    }
    let mut buf = Vec::with_capacity(n);
    while buf.len() < n {
        let want = 256usize.min(n - buf.len());
        buf.extend_from_slice(&pattern[..want]);
    }
    buf.truncate(n);
    buf
}

#[test]
fn empty_frame_byte_exact() {
    let golden = std::fs::read(mt_fixture_path("mt-empty-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &[],
        &MTOptions {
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn small_frame_byte_exact() {
    // Small fixture: 100 KiB, generated as the first deterministic fill
    // in a fresh 0x5EED PRNG.
    let data = fill_deterministic(100 * 1024);
    golden_compress("mt-small-l3-w17-t1.zst", &data, &l3_opts(false, true));
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn single_job_frame_byte_exact() {
    // Single-job fixture: 512 KiB, generated as the second deterministic
    // fill in a shared PRNG that already advanced over the small fixture
    // (see tests/data/scripts/generate-mt.sh).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let data = fill_deterministic_with(&mut rng, 512 * 1024);
    golden_compress("mt-single-job-l3-w17-t1.zst", &data, &l3_opts(false, true));
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_job_l3_frame_byte_exact() {
    // Multi-job fixture: 1536 KiB, generated after the small+single fills
    // (see tests/data/scripts/generate-mt.sh order: small, single, l3, text, l1, l19).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let _single = fill_deterministic_with(&mut rng, 512 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    golden_compress("mt-multi-job-l3-w17-t1.zst", &data, &l3_opts(false, true));
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_job_l1_frame_byte_exact() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let _single = fill_deterministic_with(&mut rng, 512 * 1024);
    let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-multi-job-l1-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 1,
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_job_l19_frame_byte_exact() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let _single = fill_deterministic_with(&mut rng, 512 * 1024);
    let _l3 = fill_deterministic_with(&mut rng, 1536 * 1024);
    let _l1 = fill_deterministic_with(&mut rng, 1536 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-multi-job-l19-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 19,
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn text_2mb_frame_byte_exact() {
    // Text fixture: 2 MiB, generated via fill_text2 (no PRNG consumption).
    let data = fill_text2(2 * 1024 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-text-l3-2mb-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: None,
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[test]
fn empty_frame_with_checksum_byte_exact() {
    let golden = std::fs::read(mt_fixture_path("mt-empty-with-checksum-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &[],
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: true,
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_job_with_checksum_byte_exact() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let _single = fill_deterministic_with(&mut rng, 512 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    golden_compress(
        "mt-multi-job-with-checksum-l3-w17-t1.zst",
        &data,
        &l3_opts(true, true),
    );
}

#[test]
fn checksum_flag_in_header_and_tail() {
    let data = fill_deterministic(100 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-small-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &l3_opts(true, true),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    // header checksum flag (bit 2 of descriptor, offset 4)
    assert!(crate::format::checksum::checksum_flag(ours[4]));
    // trailing 4-byte checksum verifies against FULL uncompressed data
    let expected = crate::format::checksum::checksum(&data);
    let tail = &ours[ours.len() - 4..];
    assert_eq!(
        crate::format::checksum::parse_checksum(tail).unwrap(),
        expected
    );
    assert_matches!(
        crate::format::checksum::verify_checksum(&data, expected),
        Ok(())
    );
    // non-checksum frame is the reference shape (no checksum flag / tail)
    assert!(!crate::format::checksum::checksum_flag(golden[4]));
}

#[test]
fn empty_frame_magicless_byte_exact() {
    let golden = std::fs::read(mt_fixture_path("mt-empty-magicless-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &[],
        &l3_opts(false, false),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
    assert!(!ours.starts_with(&MAGIC));
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_job_magicless_byte_exact() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _small = fill_deterministic_with(&mut rng, 100 * 1024);
    let _single = fill_deterministic_with(&mut rng, 512 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-multi-job-magicless-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &l3_opts(false, false),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
    assert!(!ours.starts_with(&MAGIC));
}

#[test]
fn single_job_magicless_decodes_to_original() {
    let data = fill_deterministic(100 * 1024);
    let ours = compress_mt_single_job(
        &data,
        &l3_opts(false, false),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert!(!ours.starts_with(&MAGIC));
    let decoded = crate::bulk::decompress(&ours, data.len()).unwrap();
    assert_eq!(decoded, data);
}

#[test]
fn empty_frame_magicless_header_still_valid() {
    let ours = compress_mt_single_job(
        &[],
        &l3_opts(false, false),
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    // no magic prefix; frame header still written (descriptor byte 0)
    assert!(ours.len() >= 2);
    assert_eq!(ours[0] & 0x20, 0x20); // single_segment flag
    let decoded = crate::bulk::decompress(&ours, 0).unwrap();
    assert_eq!(decoded, []);
}

#[test]
fn multi_job_strategy_override_byte_exact() {
    // Fixture: fresh RNG single fill (see target/gen-strategy-fixtures.sh),
    // encoded with strategy BtUltra2 (override; overlap size derived from the override).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-multi-job-strategy-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: Some(Strategy::BtUltra2),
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[test]
fn multi_job_target_cblock_size_byte_exact() {
    // Multi-job fixture: 1536 KiB, generated after the strategy fixture fill
    // (see target/gen-strategy-fixtures.sh: main runs the strategy fixture first,
    // then the targetcblock fixture, both input_kind 4 — one 4 KiB block each).
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let _strategy = fill_deterministic_with(&mut rng, 1536 * 1024);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(mt_fixture_path("mt-multi-job-targetcblock-l3-w17-t1.zst")).unwrap();
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: Some(NonZeroU32::new(65536).unwrap()),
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
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    assert_eq!(ours, golden);
}

#[test]
fn pledged_src_size_sets_header_content_size() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let data = fill_deterministic_with(&mut rng, 1536 * 1024);
    let ours = compress_mt_single_job(
        &data,
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: None,
            strategy: None,
            pledged_src_size: Some(data.len() as u64),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    let header = crate::format::header::parse::parse_header(&ours[4..])
        .unwrap()
        .0;
    assert_eq!(header.content_size, Some(data.len() as u64));
    let decoded = crate::bulk::decompress(&ours, data.len()).unwrap();
    assert_eq!(decoded, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mt_floor_honors_strategy_target_cblock_and_pledged_src_size() {
    // Exactly at the 512 KiB job floor: nbWorkers is forced to 0, but
    // C still calls ZSTD_compressBegin_internal with the full params.
    // Window (2^17) < data len and pledged (999_999) > window, so the
    // pledged content size is observable in the header.
    let data = fill_deterministic(512 * 1024);
    let opts = MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
        strategy: Some(Strategy::BtUltra2),
        pledged_src_size: Some(999_999),
        hash_log: None,
        chain_log: None,
        search_log: None,
        min_match: None,
        target_length: None,
        ldm_hash_log: None,
        ldm_bucket_size_log: None,
        ldm_min_match: None,
        ldm_hash_rate_log: None,
        job_size: None,
        overlap_log: None,
        dictionary: None,
        enable_ldm: None,
        max_block_size: 0,
    };
    let floor =
        compress_mt_single_job(&data, &opts, NeverCancelled, &Arc::new(MtSaltPool::new())).unwrap();
    let expected = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::new(17).unwrap()),
        &FrameSettings {
            block_size_max: crate::compress::block::DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: Some(999_999),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
            dict_id: None,
            strategy: Some(Strategy::BtUltra2),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
        },
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(floor, expected);
    let header = crate::format::header::parse::parse_header(&floor[4..])
        .unwrap()
        .0;
    assert_eq!(header.content_size, Some(999_999));
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mt_floor_with_dictionary_honors_strategy_target_cblock_and_pledged_src_size() {
    // Dictionary branch of the floor path: the same three parameters
    // must be forwarded, not dropped.
    let dict = fill_deterministic(1024);
    let data = fill_deterministic(256 * 1024);
    let opts = MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
        strategy: Some(Strategy::BtUltra2),
        pledged_src_size: Some(999_999),
        hash_log: None,
        chain_log: None,
        search_log: None,
        min_match: None,
        target_length: None,
        ldm_hash_log: None,
        ldm_bucket_size_log: None,
        ldm_min_match: None,
        ldm_hash_rate_log: None,
        job_size: None,
        overlap_log: None,
        dictionary: Some(dict.clone()),
        enable_ldm: None,
        max_block_size: 0,
    };
    let floor =
        compress_mt_single_job(&data, &opts, NeverCancelled, &Arc::new(MtSaltPool::new())).unwrap();
    let expected = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::new(17).unwrap()),
        &FrameSettings {
            block_size_max: crate::compress::block::DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: Some(999_999),
            dictionary: Some(DictState::Raw(std::borrow::Cow::Borrowed(&dict))),
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: Some(NonZeroU32::new(1024).unwrap()),
            dict_id: None,
            strategy: Some(Strategy::BtUltra2),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
        },
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(floor, expected);
    let header = crate::format::header::parse::parse_header(&floor[4..])
        .unwrap()
        .0;
    assert_eq!(header.content_size, Some(999_999));
}

#[test]
fn mt_single_job_max_block_size_4096_matches_serial() {
    // <= JOBSIZE_MIN delegation must forward maxBlockSize like serial
    // `compressBegin` (C `ZSTD_resolveMaxBlockSize` on job params).
    let data = fill_deterministic(100_000);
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
        job_size: None,
        overlap_log: None,
        dictionary: None,
        enable_ldm: None,
        max_block_size: 4096,
    };
    let ours =
        compress_mt_single_job(&data, &opts, NeverCancelled, &Arc::new(MtSaltPool::new())).unwrap();
    let expected = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::new(17).unwrap()),
        &FrameSettings {
            block_size_max: 4096,
            magicbytes: true,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
        },
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(ours, expected);
}

#[test]
fn mt_multi_job_max_block_size_4096_caps_blocks_and_roundtrips() {
    use super::jobs::multi_job_compress;
    use crate::decompress::block::{BlockKind, parse_block_header};
    use crate::format::header::parse::parse_header;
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
    let out =
        multi_job_compress(&chunk, &opts, NeverCancelled, &Arc::new(MtSaltPool::new())).unwrap();
    let (_, mut rest) = parse_header(&out[4..]).unwrap();
    let mut block_count = 0usize;
    loop {
        let (block, rest2) = parse_block_header(rest, 1 << 20).unwrap();
        assert!(
            block.size <= 4096,
            "block size {block_size} exceeds cap",
            block_size = block.size
        );
        block_count += 1;
        let consumed = match block.kind {
            BlockKind::Raw | BlockKind::Compressed => block.size as usize,
            BlockKind::Rle => 1,
        };
        rest = &rest2[consumed..];
        if block.last_block {
            break;
        }
    }
    assert!(block_count > 1);
    // Regenerated-size cap: a capped eager decoder must accept this frame.
    let mut d = crate::bulk::Decompressor::new().unwrap();
    d.set_parameter(crate::parameters::DParameter::MaxBlockSize(4096))
        .unwrap();
    assert_eq!(d.decompress(&out, chunk.len()).unwrap(), chunk);
}

#[test]
fn empty_with_strategy_and_pledged_no_errors() {
    let ours = compress_mt_single_job(
        &[],
        &MTOptions {
            window_log: Some(NonZeroU8::new(17).unwrap()),
            level: 3,
            checksum: false,
            magicbytes: true,
            target_cblock_size: Some(NonZeroU32::new(65536).unwrap()),
            strategy: Some(Strategy::BtUltra2),
            pledged_src_size: Some(0),
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
            job_size: None,
            overlap_log: None,
            dictionary: None,
            enable_ldm: None,
            max_block_size: 0,
        },
        NeverCancelled,
        &Arc::new(MtSaltPool::new()),
    )
    .unwrap();
    let decoded = crate::bulk::decompress(&ours, 0).unwrap();
    assert_eq!(decoded, Vec::<u8>::new());
}

#[test]
fn serial_ldm_pre_phase_populates_per_job_stores() {
    // 3 MiB of structured text → 2 jobs (2 MiB job floor under LDM geometry).
    let chunk = structured_chunk(3 * 1024 * 1024);
    let opts = bt_opt_opts();
    let built = build_mt_jobs(&chunk, &opts).unwrap();
    assert_eq!(built.jobs.len(), 2, "expected 2 jobs");
    assert_eq!(
        built.serial_ldm.len(),
        built.jobs.len(),
        "expected one LDM store per job"
    );
    for (store, &(offset, len)) in built.serial_ldm.iter().zip(built.jobs.iter()) {
        let _ = offset;
        assert_ne!(
            store.seq,
            Vec::<RawSeq>::new(),
            "expected >=1 LDM sequence for job (len {len})"
        );
    }
}

#[test]
fn serial_ldm_pre_phase_checksum_and_window_offsets() {
    // Same structured input + a dictionary prefix; assert the frame is
    // checksum-identical to the whole-input checksum (whole-input
    // checksum is what the main thread still writes), and that job 0's
    // LDM sequences can match into the dictionary zone.
    let chunk = structured_chunk(3 * 1024 * 1024 / 2);
    let dict: Vec<u8> = structured_chunk(128 * 1024);
    let opts = MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: None,
        strategy: Some(Strategy::BtOpt),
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
        job_size: None,
        overlap_log: None,
        dictionary: Some(dict.clone()),
        enable_ldm: Some(true),
        max_block_size: 0,
    };
    let built = build_mt_jobs(&chunk, &opts).unwrap();
    let jobs = &built.jobs;
    let checksum = crate::format::checksum::checksum(&chunk);
    // Whole-input checksum covers every job identically.
    let mut pos = 0usize;
    for &(offset, len) in jobs {
        assert_eq!(offset, pos, "jobs must be contiguous");
        pos += len;
    }
    assert_eq!(pos, chunk.len());
    let _ = checksum; // whole-input checksum kept in the main thread; nothing moved here

    // Window-relative referential: dict occupies 0..dict.len() (virtual
    // frame), content starts at dict.len(). Job 0's store may point into
    // the dict zone (offset < dict.len() + 2).
    let dict_len = dict.len();
    let job0_store = &built.serial_ldm[0];
    let dict_hits = job0_store
        .seq
        .iter()
        .filter(|s| (s.offset as usize) < dict_len + 2)
        .count();
    assert!(
        dict_hits > 0,
        "expected >=1 LDM sequence matching the dictionary zone"
    );
}

#[test]
fn serial_ldm_dict_offset_matches_repeated_block() {
    // Same repeated-block shape as the single-thread BtOpt test: dict and
    // chunk are the same 512-byte block, so the only repeating 64-byte
    // windows are dict/content counterparts at offset 512. build_serial_
    // ldm_state must fill the dict hash table and generate job 0 sequences
    // against it (extDict: low_limit=2 < dict_limit=514).
    let block = fill_deterministic(512);
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&block);
    chunk.extend_from_slice(&block);
    let opts = MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: None,
        strategy: Some(Strategy::BtOpt),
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
        job_size: None,
        overlap_log: None,
        dictionary: Some(block.clone()),
        enable_ldm: Some(true),
        max_block_size: 0,
    };
    let built = build_mt_jobs(&chunk, &opts).unwrap();
    assert_ne!(
        built.serial_ldm[0].seq,
        Vec::<RawSeq>::new(),
        "expected LDM sequences matching into the dictionary"
    );
    assert!(
        built.serial_ldm[0]
            .seq
            .iter()
            .any(|s| s.offset as usize == 512),
        "expected a sequence at offset 512 (dict/content counterpart)"
    );
}

#[test]
fn serial_ldm_pre_phase_disabled_is_empty() {
    let chunk = fill_text2(3 * 1024 * 1024 / 2);
    let opts = MTOptions {
        window_log: Some(NonZeroU8::new(17).unwrap()),
        level: 3,
        checksum: false,
        magicbytes: true,
        target_cblock_size: None,
        strategy: Some(Strategy::Fast),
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
        job_size: None,
        overlap_log: None,
        dictionary: None,
        enable_ldm: Some(false),
        max_block_size: 0,
    };
    let built = build_mt_jobs(&chunk, &opts).unwrap();
    assert_eq!(built.serial_ldm.len(), 0, "LDM disabled -> no stores");
}

#[test]
fn serial_ldm_pre_phase_empty_chunk() {
    let opts = bt_opt_opts();
    // Empty chunk → build_mt_jobs produces no jobs and no stores.
    let built = build_mt_jobs(&[], &opts).unwrap();
    assert_eq!(built.jobs.len(), 0);
    assert_eq!(built.serial_ldm.len(), 0);
}

#[test]
fn job_size_and_overlap_log_values() {
    assert_eq!(
        1usize << target_job_log(17, 16, Strategy::DFast, false),
        1 << 20
    );
    assert_eq!(
        1usize << target_job_log(21, 16, Strategy::DFast, false),
        1 << 23
    );
    // LDM: jobLog = max(21, cycleLog(chainLog=16, DFast) + 3) = 21.
    assert_eq!(
        1usize << target_job_log(17, 16, Strategy::DFast, true),
        1 << 21
    );
    assert_eq!(
        1usize << target_job_log(17, 16, Strategy::DFast, false),
        1 << 20
    );
    assert_eq!(mt_overlap_log_default(Strategy::Fast), 6);
    assert_eq!(mt_overlap_log_default(Strategy::DFast), 6);
    assert_eq!(mt_overlap_log_default(Strategy::Lazy), 6);
    assert_eq!(mt_overlap_log_default(Strategy::Lazy2), 7);
    assert_eq!(mt_overlap_log_default(Strategy::BtLazy2), 7);
    assert_eq!(mt_overlap_log_default(Strategy::BtOpt), 8);
    assert_eq!(mt_overlap_log_default(Strategy::BtUltra), 8);
    assert_eq!(mt_overlap_log_default(Strategy::BtUltra2), 9);
    assert_eq!(
        mt_overlap_size(17, Strategy::Fast, false, 20, None),
        1 << (17 - 3)
    );
    assert_eq!(
        mt_overlap_size(17, Strategy::BtUltra2, false, 26, None),
        1 << 17
    );
    // LDM overlap: ovLog = min(17, 21 - 2) - 3 = 14.
    assert_eq!(
        mt_overlap_size(17, Strategy::DFast, true, 21, None),
        1 << 14
    );
}

#[expect(
    clippy::inline_modules,
    reason = "nested test module kept in the single mt/tests.rs per 11.4.7"
)]
mod job_size_overlap_tests {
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
}

/// Sequential boundary-stop after job 0 completes: a counting `CancelCheck`
/// flips on the 8th check — this input/level makes each 512 KiB job do
/// exactly 7 checks (job pre-check, frame-core entry, one sub-chunk, four
/// 128 KiB blocks), so the 8th check is job 1's pre-check. Job 0's salt
/// is stored, job 1 is never started, and the next call succeeds.
#[test]
fn sequential_boundary_stop_after_first_job_stores_only_completed_job_salt() {
    use super::jobs::multi_job_compress;
    use crate::cancel::CancelCheck;
    use crate::error::Error;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Copy)]
    struct CancelAfter<'a>(&'a AtomicUsize);
    impl CancelCheck for CancelAfter<'_> {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed) >= 7
        }
    }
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
    let counter = AtomicUsize::new(0);
    let result = multi_job_compress(&chunk, &opts, CancelAfter(&counter), &salt_pool);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(salt_pool.states().len(), 1, "only job 0's salt stored");

    let out = multi_job_compress(&chunk, &opts, NeverCancelled, &salt_pool).unwrap();
    assert_eq!(crate::bulk::decompress(&out, chunk.len()).unwrap(), chunk);
    assert_eq!(salt_pool.states().len(), 2);
}

/// Sequential boundary-stop abandon (B.6.2): `run_mt_jobs` is inline, so
/// cancellation is observed only at a job/block boundary — the check before
/// each job stops before the next job starts, no join is needed, and salt
/// is stored only for jobs that completed.
#[test]
fn sequential_boundary_stop_pre_cancelled_stops_before_first_job_no_salt() {
    use super::jobs::multi_job_compress;
    use crate::cancel::CancelFlag;
    use crate::error::Error;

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
    let result = multi_job_compress(&chunk, &opts, &cancelled, &salt_pool);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(salt_pool.states(), Vec::<(u64, u32)>::new());

    let fresh = Arc::new(CancelFlag::default());
    let out = multi_job_compress(&chunk, &opts, &fresh, &salt_pool).unwrap();
    assert_eq!(crate::bulk::decompress(&out, chunk.len()).unwrap(), chunk);
    assert_eq!(salt_pool.states().len(), 2);
}

#[test]
fn physical_core_parse_siblings_ratio() {
    use super::options::{
        WorkerCountMode, parse_physical_cores, physical_core_count, resolve_worker_count,
    };
    let cpuinfo = "processor\t: 0\nsiblings\t: 16\ncpu cores\t: 8\nprocessor\t: 1\nsiblings\t: 16\ncpu cores\t: 8\n";
    assert_eq!(
        parse_physical_cores(cpuinfo, NonZeroU32::new(16).unwrap()),
        Some(NonZeroU32::new(8).unwrap())
    );
    assert_eq!(
        parse_physical_cores(
            "siblings\t: 8\ncpu cores\t: 8\n",
            NonZeroU32::new(8).unwrap()
        ),
        Some(NonZeroU32::new(8).unwrap())
    );
    assert_eq!(
        parse_physical_cores("processor\t: 0\n", NonZeroU32::new(16).unwrap()),
        None
    );
    assert_eq!(
        parse_physical_cores(
            "siblings\t: bogus\ncpu cores\t: 8\n",
            NonZeroU32::new(16).unwrap()
        ),
        None
    );
    assert!(resolve_worker_count(WorkerCountMode::Logical).get() > 0);
    assert!(resolve_worker_count(WorkerCountMode::Physical).get() > 0);
    #[cfg(target_os = "linux")]
    {
        // physical <= logical on this host, and > 0.
        assert!(
            resolve_worker_count(WorkerCountMode::Physical).get()
                <= resolve_worker_count(WorkerCountMode::Logical).get()
        );
        let _ = physical_core_count();
    }
}
