//! Dictionary finalize: `finalize_dictionary` (C `ZDICT_finalizeDictionary`).
//!
//! Structurally faithful only: entropy stats come from `TrainingStats`
//! (sample-internal, level-blind), not from C's dict-aware compression of
//! the samples, so the header bytes need not match C for the same inputs.
//! No `compression_level`: it would only feed that missing dict-aware
//! collector, so it is omitted rather than stored as a fake.

use super::entropy::write_entropy_tables;
use super::state::{ZSTD_MAGIC_DICTIONARY, invalid_dictionary, validate};
use super::stats::TrainingStats;
use crate::common::highbit32;
use crate::error::Error;
use xxhash_rust::xxh64::xxh64;

// C `zdict.h`: ZDICT_DICTSIZE_MIN.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "finalize used only by tests until a B.5 public-API decision"
    )
)]
const ZDICT_DICTSIZE_MIN: usize = 256;
// Mirrors C `ZDICT_maxRep` over `repStartValue = {1, 4, 8}`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "finalize used only by tests until a B.5 public-API decision"
    )
)]
const MIN_CONTENT_SIZE: usize = 8;

/// Finalizes a caller-supplied dictionary `content` against `samples`,
/// mirroring C `ZDICT_finalizeDictionary`: magic + dictID + entropy tables
/// (Huffman log 11 with flatLit fallback, FSE normalize x3, reps [1, 4, 8]),
/// then the (head-kept, possibly shrunk) content zero-padded before it to at
/// least 8 bytes.
///
/// `dict_id == 0` computes the auto ID `XXH64(content, 0) % ((1<<31) - 32768) + 32768` over the original, pre-shrink content; any non-zero value, including reserved ranges, is used verbatim. `offcode_max` is derived from the pre-shrink content size, not `max_size`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "finalize used only by tests until a B.5 public-API decision"
    )
)]
pub(crate) fn finalize_dictionary(
    content: &[u8],
    samples: &[&[u8]],
    max_size: usize,
    dict_id: u32,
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

    let mut stats = TrainingStats::default();
    stats.collect_samples(samples.iter().copied());

    let content_u32 = u32::try_from(content.len()).unwrap_or(u32::MAX);
    let offcode_max = highbit32(content_u32.saturating_add(128 << 10));
    let offcode_max_u8 = u8::try_from(offcode_max).unwrap_or(u8::MAX);
    let mut header = Vec::new();
    write_entropy_tables(&stats, offcode_max_u8, &mut header)?;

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

#[cfg(test)]
mod tests {
    use super::*;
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
        let dict = finalize_dictionary(&content, &refs, 2000, 0).expect("finalize should succeed");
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
                finalize_dictionary(&content, &refs, 2000, id).expect("finalize should succeed");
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
            finalize_dictionary(&content, &refs, 500, 42),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
        let small = fill_content(10, b'A');
        assert_matches!(
            finalize_dictionary(&small, &refs, 100, 42),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
        assert_matches!(
            finalize_dictionary(&small, &refs, 255, 42),
            Err(e) if matches!(e, Error::DestinationTooSmall) && e.to_string() == "destination buffer is too small"
        );
    }

    #[test]
    fn header_parses_via_validate_and_build_dict_entropy() {
        let content = fill_content(1000, b'A');
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&content, &refs, 2000, 12345).expect("finalize should succeed");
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
        // Last 12 bytes before content are reps [1, 4, 8].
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
        assert_eq!(entropy.tables.rep, [1, 4, 8]);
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
        let dict = finalize_dictionary(&content, &refs, 256, 42).expect("finalize should succeed");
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
        let dict = finalize_dictionary(&content, &refs, 256, 0).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, auto_id(&content));
    }

    #[test]
    fn stored_content_below_8_is_zero_padded_before_content() {
        let samples = gen_samples();
        let refs = sample_refs(&samples);
        let dict =
            finalize_dictionary(&[0xaa, 0xbb], &refs, 256, 7).expect("finalize should succeed");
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
        let dict = finalize_dictionary(&[], &refs, 256, 9).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert_eq!(info.dict_id, 9);
        assert_eq!(dict.len(), info.content_offset + 8);
        assert_eq!(&dict[info.content_offset..], &[0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn no_samples_succeeds() {
        let content = fill_content(1000, b'A');
        let dict = finalize_dictionary(&content, &[], 2000, 11).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 11);
        assert_eq!(&dict[info.content_offset..], &content[..]);
    }

    #[test]
    fn two_byte_content_succeeds() {
        let dict = finalize_dictionary(&[1, 2], &[], 256, 5).expect("finalize should succeed");
        let info = validate(&dict).expect("dict should validate");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 5);
        assert_eq!(dict.len(), info.content_offset + 8);
        assert_eq!(&dict[info.content_offset + 6..], &[1, 2]);
    }
}
