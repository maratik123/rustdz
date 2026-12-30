//! Dictionary finalize: `finalize_dictionary` (C `ZDICT_finalizeDictionary`)
//! and `gen_random_dict` (C `decodecorpus.c` `genRandomDict`).
//!
//! Entropy stats come from `DictAwareStats` (C `ZDICT_countEStats`):
//! each sample is compressed once against the dictionary content with
//! the CDict-derived params, so the header bytes match C for the same
//! inputs. Level 0 selects the default level (3), as in C.

use super::entropy::write_entropy_tables;
use super::state::{ZSTD_MAGIC_DICTIONARY, invalid_dictionary, validate};
use super::stats::DictAwareStats;
use crate::common::highbit32;
use crate::compress::params::{
    ParamOverrides, adjust_cparams, clamp_params, params_for_level_and_size,
};
use crate::error::Error;
use crate::workspace::CompressWorkspace;
use xxhash_rust::xxh64::xxh64;

// C `zdict.h`: ZDICT_DICTSIZE_MIN.
const ZDICT_DICTSIZE_MIN: usize = 256;
// Mirrors C `ZDICT_maxRep` over `repStartValue = {1, 4, 8}`.
const MIN_CONTENT_SIZE: usize = 8;

/// Finalizes a caller-supplied dictionary `content` against `samples`,
///
/// mirroring C `ZDICT_finalizeDictionary`: magic + dictID + entropy tables
/// (Huffman log 11 with flatLit fallback, FSE normalize x3, reps `RepHistory::new()`),
/// then the (head-kept, possibly shrunk) content zero-padded before it to at
/// least 8 bytes.
///
/// `dict_id == 0` computes the auto ID `XXH64(content, 0) % ((1<<31) - 32768) + 32768` over the original, pre-shrink content; any non-zero value, including reserved ranges, is used verbatim. `offcode_max` is derived from the pre-shrink content size, not `max_size`. `compression_level == 0` selects the default level (3), as in C; the level feeds `ZDICT_countEStats` via `ZSTD_getParams(compressionLevel, averageSampleSize, dictBufferSize)` re-adjusted for a `CDict` (small-source assumption, 513 bytes).
/// # Errors
///
/// Returns `Error::DestinationTooSmall` when `max_size` is too small, `Error::InvalidLevel` when `compression_level` is out of range, and `Error::InvalidDictionary` when the finalized header does not validate.
pub fn finalize_dictionary(
    content: &[u8],
    samples: &[&[u8]],
    max_size: usize,
    dict_id: u32,
    compression_level: i32,
) -> Result<Vec<u8>, Error> {
    if max_size < content.len() || max_size < ZDICT_DICTSIZE_MIN {
        return Err(Error::DestinationTooSmall);
    }

    let dict_id = if dict_id == 0 {
        let random_id = xxh64(content, 0);
        u32::try_from(random_id % ((1u64 << 31) - 32768))
            .unwrap_or(0)
            .wrapping_add(32768)
    } else {
        dict_id
    };

    let level = if compression_level == 0 {
        3
    } else {
        compression_level
    };
    let total_sample_size: usize = samples.iter().map(|s| s.len()).sum();
    let average_sample_size = total_sample_size / (samples.len() + usize::from(samples.is_empty()));
    let base_params = params_for_level_and_size(
        level,
        u64::try_from(average_sample_size).unwrap_or(u64::MAX),
        None,
        None,
        u64::try_from(content.len()).unwrap_or(u64::MAX),
        ParamOverrides::default(),
    )?;
    // C `ZSTD_createCDict_advanced2`: the passed params are re-adjusted
    // with a 513-byte small-source assumption (unknown hint + dict).
    let cdict_params = if content.is_empty() {
        base_params
    } else {
        adjust_cparams(
            clamp_params(base_params),
            513,
            u64::try_from(content.len()).unwrap_or(u64::MAX),
        )
    };

    let mut dict_stats = DictAwareStats::default();
    let mut workspace = CompressWorkspace::new();
    dict_stats.collect_samples(content, samples, base_params, cdict_params, &mut workspace);

    let content_u32 = u32::try_from(content.len()).unwrap_or(u32::MAX);
    let offcode_max = highbit32(content_u32.saturating_add(128 << 10));
    let offcode_max_u8 = u8::try_from(offcode_max).unwrap_or(u8::MAX);
    let mut header = Vec::new();
    write_entropy_tables(&dict_stats.stats, offcode_max_u8, &mut header)?;

    let mut out = Vec::new();
    out.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
    out.extend_from_slice(&dict_id.to_le_bytes());
    out.extend_from_slice(&header);
    let h_size = out.len();

    let stored_len = content.len().min(max_size.saturating_sub(h_size));
    let padding_size = if stored_len < MIN_CONTENT_SIZE {
        if h_size + MIN_CONTENT_SIZE > max_size {
            return Err(Error::DestinationTooSmall);
        }
        MIN_CONTENT_SIZE - stored_len
    } else {
        0
    };
    out.extend_from_slice(&vec![0u8; padding_size]);
    out.extend_from_slice(&content[..stored_len]);

    let info = validate(&out)?;
    if !info.full_magic || info.dict_id == 0 {
        return Err(invalid_dictionary());
    }
    Ok(out)
}

const fn rand_next(seed: &mut u32) -> u32 {
    const PRIME1: u32 = 2_654_435_761;
    const PRIME2: u32 = 2_246_822_519;
    let mut rand32 = *seed;
    rand32 = rand32.wrapping_mul(PRIME1);
    rand32 = rand32.wrapping_add(PRIME2);
    rand32 = rand32.rotate_left(13);
    *seed = rand32;
    rand32.rotate_left(27)
}

fn rand_buffer(seed: &mut u32, out: &mut [u8]) {
    let mut i = 0usize;
    while i + 4 <= out.len() {
        out[i..i + 4].copy_from_slice(&rand_next(seed).to_le_bytes());
        i += 4;
    }
    while i < out.len() {
        out[i] = u8::try_from(rand_next(seed) & 0xff).unwrap_or(0);
        i += 1;
    }
}

/// Generates a deterministic random dictionary.
///
/// Port of C `decodecorpus.c` `genRandomDict`, returning the whole
/// `dict_size` buffer. `notificationLevel` has no Rust analogue: in C it
/// only prints diagnostics, never changes the bytes.
///
/// # Errors
///
/// Returns `Error::DestinationTooSmall` when `dict_size` is too small
/// (C's `dictContentSize < ZDICT_CONTENTSIZE_MIN` / `dictSize < ZDICT_DICTSIZE_MIN`
/// pre-check), or the error from [`finalize_dictionary`].
pub fn gen_random_dict(dict_id: u32, seed: u32, dict_size: usize) -> Result<Vec<u8>, Error> {
    if dict_size < ZDICT_DICTSIZE_MIN {
        return Err(Error::DestinationTooSmall);
    }
    let header_size = (dict_size / 4).max(ZDICT_DICTSIZE_MIN);
    let content_size = dict_size - header_size;
    if content_size < 128 {
        return Err(Error::DestinationTooSmall);
    }

    let mut samples: Vec<Vec<u8>> = Vec::new();
    let mut curr_size = 1usize;
    for value in 1..=4u8 {
        samples.push(vec![value; curr_size]);
        curr_size *= 16;
    }
    let refs: Vec<&[u8]> = samples.iter().map(|s| &s[..]).collect();

    let mut full = vec![0u8; dict_size];
    let mut seed = seed;
    rand_buffer(&mut seed, &mut full[header_size..]);

    let mut finalized = finalize_dictionary(&full[header_size..], &refs, dict_size, dict_id, 0)?;
    // C writes the header and memmoves the content into `full` in place,
    // leaving the tail beyond the finalized length as the original
    // RAND-filled bytes; callers use the whole `dict_size` buffer.
    if finalized.len() < dict_size {
        finalized.extend_from_slice(&full[finalized.len()..]);
    }
    Ok(finalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::RepHistory;
    use crate::dict::state::{ZSTD_MAGIC_DICTIONARY, build_dict_entropy, validate};
    use crate::dict::{DecoderDictionary, EncoderDictionary};
    use crate::error::Error;
    use std::assert_matches;
    use xxhash_rust::xxh64::xxh64;

    fn gen_samples() -> Vec<Vec<u8>> {
        // genRandomDict-like: values 1..4, sizes 1, 16, 256, 4096.
        [1usize, 16, 256, 4096]
            .into_iter()
            .enumerate()
            .map(|(i, size)| vec![u8::try_from(i + 1).unwrap_or(0); size])
            .collect()
    }

    fn fill_content(n: usize, base: u8) -> Vec<u8> {
        (0..n)
            .map(|i| base.wrapping_add(u8::try_from(i % 251).unwrap_or(0)))
            .collect()
    }

    fn sample_refs(samples: &[Vec<u8>]) -> Vec<&[u8]> {
        samples.iter().map(|v| &v[..]).collect()
    }

    fn auto_id(content: &[u8]) -> u32 {
        u32::try_from(xxh64(content, 0) % ((1u64 << 31) - 32768))
            .unwrap_or(0)
            .wrapping_add(32768)
    }

    #[test]
    fn auto_dict_id_matches_formula() {
        let content = fill_content(1000, b'A');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&content, &refs, 2000, 0, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, auto_id(&content));
        assert!((32768..=(1 << 31) - 32768 + 32768 - 1).contains(&info.dict_id));
        assert_eq!(
            u32::from_le_bytes([dict[0], dict[1], dict[2], dict[3]]),
            ZSTD_MAGIC_DICTIONARY
        );
        assert_eq!(
            u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]),
            info.dict_id
        );
    }

    #[test]
    fn explicit_dict_id_verbatim_including_reserved() {
        let content = fill_content(1000, b'A');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        for id in [12345u32, 0x8000_0001, 1, 32767] {
            let dict =
                finalize_dictionary(&content, &refs, 2000, id, 3).expect("finalize should succeed");
            let info = validate(&dict).expect("dict should validate");
            assert!(info.full_magic);
            assert_eq!(info.dict_id, id);
            assert_eq!(u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]), id);
        }
    }

    #[test]
    fn capacity_errors_are_destination_too_small() {
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let content = fill_content(1000, b'A');
        assert_matches!(
            finalize_dictionary(&content, &refs, 500, 42, 3),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
        let small = fill_content(10, b'A');
        assert_matches!(
            finalize_dictionary(&small, &refs, 100, 42, 3),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
        assert_matches!(
            finalize_dictionary(&small, &refs, 255, 42, 3),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
    }

    #[test]
    fn header_parses_via_validate_and_build_dict_entropy() {
        let content = fill_content(1000, b'A');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&content, &refs, 2000, 12345, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 12345);
        assert_eq!(
            u32::from_le_bytes([dict[0], dict[1], dict[2], dict[3]]),
            ZSTD_MAGIC_DICTIONARY
        );
        // No shrink/padding: stored content is the full input, after the header.
        assert_eq!(info.content_offset + content.len(), dict.len());
        assert_eq!(&dict[info.content_offset..], &content[..]);
        // Last 12 bytes before content are reps RepHistory::new().
        let rep_bytes = &dict[info.content_offset - 12..info.content_offset];
        assert_eq!(
            u32::from_le_bytes([rep_bytes[0], rep_bytes[1], rep_bytes[2], rep_bytes[3]]),
            1
        );
        assert_eq!(
            u32::from_le_bytes([rep_bytes[4], rep_bytes[5], rep_bytes[6], rep_bytes[7]]),
            4
        );
        assert_eq!(
            u32::from_le_bytes([rep_bytes[8], rep_bytes[9], rep_bytes[10], rep_bytes[11]]),
            8
        );
        let entropy = build_dict_entropy(&dict[8..]).expect("entropy should parse");
        assert_eq!(entropy.tables.rep, RepHistory::new());
        // Prepared-dictionary round-trip.
        let encoder = EncoderDictionary::try_copy(&dict, 3).expect("prepared should load");
        assert!(encoder.full_magic());
        assert_eq!(encoder.dict_id(), 12345);
        assert_eq!(encoder.content_offset(), info.content_offset);
        let decoder = DecoderDictionary::try_new(&dict).expect("prepared should load");
        assert!(decoder.full_magic());
        assert_eq!(decoder.dict_id(), 12345);
        assert_eq!(decoder.content_offset(), info.content_offset);
    }

    #[test]
    fn shrink_keeps_head_of_content() {
        let content = fill_content(256, b'Q');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&content, &refs, 256, 42, 3).expect("finalize should succeed");
        assert_eq!(dict.len(), 256);
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, 42);
        // Header size is stats-dependent (Rust stats differ from C's
        // dict-aware collector); the stored content is the head of the
        // original, shrunk to whatever capacity the header leaves.
        let stored_len = dict.len() - info.content_offset;
        assert_eq!(&dict[info.content_offset..], &content[..stored_len]);
        assert_eq!(dict[info.content_offset], b'Q');
        assert_eq!(dict[info.content_offset + 10], content[10]);
    }

    #[test]
    fn auto_id_uses_pre_shrink_content() {
        let content = fill_content(256, b'Q');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&content, &refs, 256, 0, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, auto_id(&content));
    }

    #[test]
    fn stored_content_below_8_is_zero_padded_before_content() {
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&[0xaa, 0xbb], &refs, 256, 7, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, 7);
        // Stored area is exactly 8 bytes: 6 zero pad bytes, then the 2-byte content.
        assert_eq!(dict.len(), info.content_offset + 8);
        assert_eq!(
            &dict[info.content_offset..info.content_offset + 6],
            &[0, 0, 0, 0, 0, 0]
        );
        assert_eq!(&dict[info.content_offset + 6..], &[0xaa, 0xbb]);
    }

    #[test]
    fn empty_content_is_zero_padded_to_8() {
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict = finalize_dictionary(&[], &refs, 256, 9, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, 9);
        assert_eq!(dict.len(), info.content_offset + 8);
        assert_eq!(&dict[info.content_offset..], &[0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn no_samples_succeeds() {
        let content = fill_content(1000, b'A');
        let dict =
            finalize_dictionary(&content, &[], 2000, 11, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 11);
        assert_eq!(&dict[info.content_offset..], &content[..]);
    }

    #[test]
    fn two_byte_content_succeeds() {
        let dict = finalize_dictionary(&[1, 2], &[], 256, 5, 3).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 5);
        assert_eq!(dict.len(), info.content_offset + 8);
        assert_eq!(&dict[info.content_offset + 6..], &[1, 2]);
    }

    // Golden byte-parity vs C `ZDICT_finalizeDictionary`
    // (tests/data/scripts/generate-16.6.sh).
    const GOLDEN_LEVEL0: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/finalize_level0.bin"
    ));
    const GOLDEN_LEVEL3: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/finalize_level3.bin"
    ));
    const GOLDEN_LEVEL22: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/finalize_level22.bin"
    ));
    const GOLDEN_GENRANDOM_0: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/genrandom_0.bin"
    ));
    const GOLDEN_GENRANDOM_1: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/genrandom_1.bin"
    ));
    const GOLDEN_GENRANDOM_2: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/zdict/genrandom_2.bin"
    ));

    fn golden_finalize(level: i32) -> Vec<u8> {
        let content = fill_content(1000, b'A');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        finalize_dictionary(&content, &refs, 2000, 12345, level)
            .expect("golden finalize should succeed")
    }

    #[test]
    fn finalize_byte_parity_level3() {
        assert_eq!(golden_finalize(3), GOLDEN_LEVEL3);
    }

    #[test]
    fn finalize_level0_matches_level3() {
        assert_eq!(golden_finalize(0), GOLDEN_LEVEL0);
        assert_eq!(golden_finalize(0), golden_finalize(3));
        assert_eq!(GOLDEN_LEVEL0, GOLDEN_LEVEL3);
    }

    #[test]
    fn finalize_byte_parity_level22() {
        assert_eq!(golden_finalize(22), GOLDEN_LEVEL22);
    }

    #[test]
    fn level22_params_window_and_offcode_max() {
        use crate::compress::params::nz;
        use crate::compress::params::{ParamOverrides, params_for_level_and_size};
        // averageSampleSize = 4373 / 4 = 1093; dictBufferSize = 1000.
        let p0 = params_for_level_and_size(0, 1093, None, None, 1000, ParamOverrides::default())
            .expect("level 0 params should succeed");
        let p3 = params_for_level_and_size(3, 1093, None, None, 1000, ParamOverrides::default())
            .expect("level 3 params should succeed");
        assert_eq!(p0, p3);
        let p22 = params_for_level_and_size(22, 1093, None, None, 1000, ParamOverrides::default())
            .expect("level 22 params should succeed");
        assert_eq!(p22.window_log, nz(12));
        assert_eq!(p22.strategy, crate::parameters::Strategy::BtUltra2);
        assert_eq!(highbit32(1000u32.saturating_add(128 << 10)), 17);
    }

    #[test]
    fn gen_random_dict_byte_parity() {
        assert_eq!(
            gen_random_dict(12345, 42, 1024).expect("gen should succeed"),
            GOLDEN_GENRANDOM_0
        );
        assert_eq!(
            gen_random_dict(7, 1, 512).expect("gen should succeed"),
            GOLDEN_GENRANDOM_1
        );
        assert_eq!(
            gen_random_dict(999, 123_456, 4096).expect("gen should succeed"),
            GOLDEN_GENRANDOM_2
        );
    }

    #[test]
    fn gen_random_dict_too_small() {
        assert_matches!(
            gen_random_dict(1, 1, 256),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
        assert_matches!(
            gen_random_dict(1, 1, 383),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
    }
}
