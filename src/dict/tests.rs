use super::*;
use crate::error::Error;
use std::io;

fn synthetic_full_dict(dict_id: u32) -> Vec<u8> {
    valid_full_dict(dict_id, &[0xAB; 16])
}

#[test]
fn raw_content_is_valid() {
    let info = validate(&[0x01, 0x02, 0x03, 0x04]).expect("raw content should be valid");
    assert!(!info.full_magic);
    assert_eq!(info.dict_id, 0);
}

#[test]
fn magic_with_too_short_header_is_rejected() {
    let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
    let Err(err) = validate(&dict) else {
        panic!("short header should be rejected");
    };
    assert!(matches!(err, Error::InvalidDictionary));
    assert_eq!(err.to_string(), "zstd could not load the dictionary");
}

#[test]
fn magic_with_partial_dict_id_is_rejected() {
    // Lengths 5..=7 have a magic but no complete dictID: still rejected,
    // unlike a naive <8 check which would accept them as raw content.
    for len in 5..=7 {
        let mut dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        dict.resize(len, 0);
        let Err(err) = validate(&dict) else {
            panic!("magic dict of length {len} should be rejected");
        };
        assert!(matches!(err, Error::InvalidDictionary));
    }
}

#[test]
fn partial_magic_short_dict_is_raw_content() {
    // Shorter than 4 bytes cannot contain a magic, so it stays raw content.
    let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes()[..3].to_vec();
    let info = validate(&dict).expect("short raw content should be valid");
    assert!(!info.full_magic);
    assert_eq!(info.dict_id, 0);
}

#[test]
fn full_dict_parses_id() {
    let dict = synthetic_full_dict(0x1234_5678);
    let info = validate(&dict).expect("valid full dict should parse");
    assert!(info.full_magic);
    assert_eq!(info.dict_id, 0x1234_5678);
}

#[test]
fn magic_mismatch_is_raw_content_ok() {
    // Wrong magic where a full dict is expected falls back to rawContent,
    // mirroring C auto mode (only a present magic triggers full validation).
    let dict = vec![0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0];
    let info = validate(&dict).expect("non-magic content should parse as rawContent");
    assert!(!info.full_magic);
    assert_eq!(info.dict_id, 0);
}

#[test]
fn encoder_try_copy_accepts_raw_content() {
    let dict = EncoderDictionary::try_copy(b"raw content", 3).expect("raw content should be valid");
    assert!(!dict.cdict.inner.full_magic);
    assert_eq!(dict.cdict.inner.dict_id, 0);
    assert_eq!(dict.cdict.level, 3);
    match &dict.cdict.inner.bytes {
        DictBytes::Owned(b) => assert_eq!(b.as_slice(), b"raw content"),
        DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
    }
}

#[test]
fn decoder_try_copy_accepts_raw_content() {
    let dict = DecoderDictionary::try_copy(b"raw content").expect("raw content should be valid");
    assert!(!dict.ddict.inner.full_magic);
    match &dict.ddict.inner.bytes {
        DictBytes::Owned(b) => assert_eq!(b.as_slice(), b"raw content"),
        DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
    }
}

#[test]
fn encoder_try_new_borrows_bytes() {
    let content = valid_full_dict(0x42, &[0xAB; 16]);
    let dict = EncoderDictionary::try_new(&content, 1).expect("full dict should be valid");
    assert!(dict.cdict.inner.full_magic);
    assert_eq!(dict.cdict.inner.dict_id, 0x42);
    match &dict.cdict.inner.bytes {
        DictBytes::Borrowed(b) => assert_eq!(*b, content.as_slice()),
        DictBytes::Owned(_) => panic!("new variant must borrow bytes"),
    }
}

#[test]
fn decoder_try_new_borrows_bytes() {
    let content = valid_full_dict(0x42, &[0xAB; 16]);
    let dict = DecoderDictionary::try_new(&content).expect("full dict should be valid");
    assert!(dict.ddict.inner.full_magic);
    match &dict.ddict.inner.bytes {
        DictBytes::Borrowed(b) => assert_eq!(*b, content.as_slice()),
        DictBytes::Owned(_) => panic!("new variant must borrow bytes"),
    }
}

#[test]
fn encoder_copy_is_owned_and_static() {
    let content = valid_full_dict(0x42, &[0xAB; 16]);
    let dict: EncoderDictionary<'static> = EncoderDictionary::try_copy(&content, 3).unwrap();
    match &dict.cdict.inner.bytes {
        DictBytes::Owned(b) => assert_eq!(b.as_slice(), content.as_slice()),
        DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
    }
}

#[test]
fn accessors_raw_owned() {
    let dict = EncoderDictionary::try_copy(b"raw content", 3).expect("raw should be valid");
    assert_eq!(dict.bytes(), b"raw content");
    assert_eq!(dict.dict_id(), 0);
    assert!(!dict.full_magic());
    assert_eq!(dict.level(), 3);
    let decoder = DecoderDictionary::try_copy(b"raw content").expect("raw should be valid");
    assert_eq!(decoder.bytes(), b"raw content");
    assert_eq!(decoder.dict_id(), 0);
    assert!(!decoder.full_magic());
}

#[test]
fn accessors_full_owned() {
    let content = synthetic_full_dict(0x1234);
    let encoder = EncoderDictionary::try_copy(&content, 5).expect("full should be valid");
    assert_eq!(encoder.bytes(), content.as_slice());
    assert_eq!(encoder.dict_id(), 0x1234);
    assert!(encoder.full_magic());
    assert_eq!(encoder.level(), 5);
    let decoder = DecoderDictionary::try_copy(&content).expect("full should be valid");
    assert_eq!(decoder.bytes(), content.as_slice());
    assert_eq!(decoder.dict_id(), 0x1234);
    assert!(decoder.full_magic());
}

#[test]
fn accessors_raw_borrowed() {
    let content = b"raw content".to_vec();
    let encoder = EncoderDictionary::try_new(&content, 3).expect("raw should be valid");
    assert_eq!(encoder.bytes(), content.as_slice());
    assert_eq!(encoder.dict_id(), 0);
    assert!(!encoder.full_magic());
    assert_eq!(encoder.level(), 3);
    let decoder = DecoderDictionary::try_new(&content).expect("raw should be valid");
    assert_eq!(decoder.bytes(), content.as_slice());
    assert_eq!(decoder.dict_id(), 0);
    assert!(!decoder.full_magic());
}

#[test]
fn accessors_full_borrowed() {
    let content = valid_full_dict(0x42, &[0xAB; 16]);
    let encoder = EncoderDictionary::try_new(&content, 1).expect("full should be valid");
    assert_eq!(encoder.bytes(), content.as_slice());
    assert_eq!(encoder.dict_id(), 0x42);
    assert!(encoder.full_magic());
    assert_eq!(encoder.level(), 1);
    let decoder = DecoderDictionary::try_new(&content).expect("full should be valid");
    assert_eq!(decoder.bytes(), content.as_slice());
    assert_eq!(decoder.dict_id(), 0x42);
    assert!(decoder.full_magic());
}

#[test]
fn encoder_try_copy_rejects_corrupt_header() {
    let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
    let Err(err) = EncoderDictionary::try_copy(&dict, 3) else {
        panic!("corrupt header must error");
    };
    assert!(matches!(err, Error::InvalidDictionary));
}

#[test]
fn decoder_try_new_rejects_corrupt_header() {
    let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
    let Err(err) = DecoderDictionary::try_new(&dict) else {
        panic!("corrupt header must error");
    };
    assert!(matches!(err, Error::InvalidDictionary));
}

#[test]
fn try_copy_rejects_corrupt_header() {
    let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
    let Err(err) = DecoderDictionary::try_copy(&dict) else {
        panic!("corrupt header must error");
    };
    assert!(matches!(err, Error::InvalidDictionary));
}

#[test]
fn from_continuous_returns_valid_dict() {
    let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
    let data: Vec<u8> = vec![sample, sample, sample, sample]
        .into_iter()
        .flat_map(|s| s.iter().copied())
        .collect();
    let sizes = vec![sample.len(), sample.len(), sample.len(), sample.len()];
    let dict = from_continuous(&data, &sizes, 512).expect("training should succeed");
    let info = validate(&dict).expect("dict should pass 4.1.1 validation");
    assert!(info.full_magic);
    assert!(info.dict_id >= 32768 && info.dict_id < (1 << 31) - 32768 + 32768);
    // Layout: magic + dictID + tables (>= 8 bytes before content).
    let hdr = &dict[..8];
    assert_eq!(
        u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
        ZSTD_MAGIC_DICTIONARY
    );
    assert_eq!(
        u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
        info.dict_id
    );
    assert!(dict.len() <= 512); // max_size honored: dict size <= capacity
    assert!(dict.len() > 8); // header + content
}

#[test]
fn from_continuous_mismatch_sizes_errors() {
    let data = vec![0u8; 100];
    let sizes = vec![50, 100];
    let Err(err) = from_continuous(&data, &sizes, 256) else {
        panic!("mismatched sizes must error");
    };
    assert_eq!(
        err.to_string(),
        "invalid argument: sample sizes don't add up"
    );
}

#[test]
fn from_continuous_tiny_max_size_errors() {
    let data = vec![0u8; 512];
    let sizes = vec![512];
    let Err(err) = from_continuous(&data, &sizes, 128) else {
        panic!("max_size below minimum must error");
    };
    assert_eq!(
        err.to_string(),
        "invalid argument: requested dictionary size is too small"
    );
}

#[test]
fn from_continuous_small_samples_error() {
    let data = vec![0u8; 64];
    let sizes = vec![64];
    let Err(err) = from_continuous(&data, &sizes, 256) else {
        panic!("too-small sample set must error");
    };
    assert_eq!(
        err.to_string(),
        "invalid argument: not enough source to create dictionary"
    );
}

#[test]
fn from_continuous_overflow_sizes_errors() {
    let data = vec![0u8; 1];
    let sizes = vec![usize::MAX, 1];
    let Err(err) = from_continuous(&data, &sizes, 256) else {
        panic!("overflowing sizes must error");
    };
    assert_eq!(
        err.to_string(),
        "invalid argument: sample sizes don't add up"
    );
}

#[test]
fn from_continuous_huge_max_size_propagates_oom() {
    let data = vec![0u8; 512];
    let sizes = vec![512];
    let Err(err) = from_continuous(&data, &sizes, usize::MAX) else {
        panic!("huge max_size must error");
    };
    assert!(matches!(err, Error::OutOfMemory(_)));
}

#[test]
fn from_samples_two_samples_ok() {
    let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
    let dict = from_samples(&[&sample[..], &sample[..], &sample[..], &sample[..]], 512)
        .expect("four samples should train");
    let info = validate(&dict).expect("dict should pass validation");
    assert!(info.full_magic);
}

#[test]
fn from_samples_small_samples_errors() {
    let small = b"ab";
    let Err(err) = from_samples(&[&small[..]], 256) else {
        panic!("tiny samples must error");
    };
    assert_eq!(
        err.to_string(),
        "invalid argument: not enough source to create dictionary"
    );
}

#[test]
fn from_sample_iterator_two_reads_ok() {
    let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
    let items = vec![
        Ok(io::Cursor::new(sample.to_vec())),
        Ok(io::Cursor::new(sample.to_vec())),
        Ok(io::Cursor::new(sample.to_vec())),
        Ok(io::Cursor::new(sample.to_vec())),
    ];
    let dict = from_sample_iterator(items, 512).expect("iterator should train");
    assert!(validate(&dict).expect("dict should validate").full_magic);
}

#[test]
fn from_sample_iterator_error_item_propagates() {
    let items: Vec<io::Result<io::Cursor<Vec<u8>>>> = vec![Err(io::Error::other("open failed"))];
    let Err(err) = from_sample_iterator(items, 512) else {
        panic!("error item must propagate");
    };
    assert_eq!(err.to_string(), "I/O error: open failed");
}

#[test]
fn from_files_temp_files_ok() {
    let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let paths: Vec<std::path::PathBuf> = (0..4)
        .map(|i| {
            let path = dir.join(format!("rustdz-4.1.4-{pid}-{i}.bin"));
            std::fs::write(&path, sample).expect("write temp sample");
            path
        })
        .collect();
    let result = from_files(paths.iter(), 512);
    for path in &paths {
        let _ = std::fs::remove_file(path);
    }
    let dict = result.expect("files should train");
    assert!(validate(&dict).expect("dict should validate").full_magic);
}
#[cfg(test)]
mod entropy_tables_tests {
    use super::super::*;
    use crate::error::Error;
    use std::assert_matches;

    fn synthetic_stats() -> TrainingStats {
        let mut stats = TrainingStats::default();
        stats.count_lit[b'a' as usize] = 40;
        stats.count_lit[b'b' as usize] = 30;
        stats.count_lit[b'c' as usize] = 20;
        stats.count_lit[b'd' as usize] = 10;
        stats.offcode_count[0] = 25;
        stats.offcode_count[1] = 20;
        stats.offcode_count[2] = 15;
        stats.offcode_count[3] = 10;
        stats.offcode_count[4] = 5;
        stats.match_length_count[0] = 30;
        stats.match_length_count[1] = 25;
        stats.match_length_count[2] = 20;
        stats.lit_length_count[0] = 35;
        stats.lit_length_count[1] = 30;
        stats.lit_length_count[2] = 25;
        stats
    }

    #[test]
    fn entropy_tables_written_for_synthetic_stats() {
        let stats = synthetic_stats();
        let mut out = Vec::new();
        let len = write_entropy_tables(&stats, 4, &mut out).expect("tables should build");
        assert!(len > 0);
        assert_eq!(out.len(), len);
        assert!(len <= HEADER_MAX_SIZE);
        // Last 12 bytes are repStartValue (1, 4, 8).
        let n = out.len();
        assert_eq!(
            u32::from_le_bytes([out[n - 12], out[n - 11], out[n - 10], out[n - 9]]),
            1
        );
        assert_eq!(
            u32::from_le_bytes([out[n - 8], out[n - 7], out[n - 6], out[n - 5]]),
            4
        );
        assert_eq!(
            u32::from_le_bytes([out[n - 4], out[n - 3], out[n - 2], out[n - 1]]),
            8
        );
    }

    #[test]
    fn entropy_tables_error_on_empty_stats() {
        let mut stats = TrainingStats::default();
        // Zero out every count — no symbols present.
        stats.count_lit.fill(0);
        stats.offcode_count.fill(0);
        stats.match_length_count.fill(0);
        stats.lit_length_count.fill(0);
        let mut out = Vec::new();
        assert_matches!(
            write_entropy_tables(&stats, 4, &mut out),
            Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
        );
    }

    #[test]
    fn entropy_tables_reject_offcode_max_too_large() {
        let stats = synthetic_stats();
        let mut out = Vec::new();
        assert_matches!(
            write_entropy_tables(&stats, 31, &mut out),
            Err(e) if matches!(e, Error::InvalidDictionary) && e.to_string() == "zstd could not load the dictionary"
        );
    }
}
#[cfg(test)]
mod training_stats_tests {
    use super::super::*;

    #[test]
    fn stats_non_empty_on_repetitive_sample() {
        let sample = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut stats = TrainingStats::default();
        stats.collect_sample(sample);
        assert!(stats.total_count() > 0);
        assert!(stats.match_length_total() > 0);
        assert!(stats.lit_length_total() > 0);
    }

    #[test]
    fn stats_non_empty_on_patterned_sample() {
        let mut sample = Vec::new();
        for i in 0..512 {
            sample.push(u8::try_from(i % 7).unwrap_or(0));
        }
        let mut stats = TrainingStats::default();
        stats.collect_sample(&sample);
        assert!(stats.total_count() > 0);
        assert!(stats.match_length_total() > 0);
    }

    #[test]
    fn stats_accumulate_over_samples() {
        let mut stats = TrainingStats::default();
        let aaa = b"a".repeat(144);
        stats.collect_samples([&aaa[..], &aaa[..]].into_iter());
        assert!(stats.total_count() > 0);
    }
}
#[cfg(test)]
mod dict_type_tests {
    use super::super::*;

    #[test]
    fn as_cdict_returns_inner_handle() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 3).expect("full dict should be valid");
        let cdict = encoder.as_cdict();
        assert!(cdict.full_magic());
        assert_eq!(cdict.dict_id(), 0x42);
        assert_eq!(cdict.level(), 3);
        assert_eq!(cdict.bytes(), content.as_slice());
    }

    #[test]
    fn as_ddict_returns_inner_handle() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let decoder = DecoderDictionary::try_new(&content).expect("full dict should be valid");
        let ddict = decoder.as_ddict();
        assert!(ddict.full_magic());
        assert_eq!(ddict.dict_id(), 0x42);
        assert_eq!(ddict.bytes(), content.as_slice());
    }

    #[test]
    fn from_cdict_roundtrip_owned() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_copy(&content, 3).expect("full should be valid");
        let cdict = encoder.as_cdict().clone();
        let rebuilt = EncoderDictionary::from_cdict(cdict);
        assert_eq!(rebuilt.as_cdict().level(), 3);
        assert_eq!(rebuilt.as_cdict().dict_id(), 0x42);
        assert_eq!(rebuilt.bytes(), content.as_slice());
    }

    #[test]
    fn from_cdict_roundtrip_borrowed() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 1).expect("full should be valid");
        let rebuilt = EncoderDictionary::from_cdict(encoder.as_cdict().clone());
        assert_eq!(rebuilt.as_cdict().level(), 1);
        assert_eq!(rebuilt.bytes(), content.as_slice());
    }

    #[test]
    fn as_cdict_borrowed_preserves_lifetime() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 3).expect("full should be valid");
        let cdict = encoder.as_cdict();
        assert_eq!(cdict.bytes().len(), content.len());
    }
}
#[cfg(test)]
mod branch_tests {
    use super::super::*;
    use crate::error::Error;
    use std::assert_matches;
    use std::io;

    fn build() -> (Vec<u8>, Vec<u8>) {
        // Returns (dict, content) for a valid full dict with a 16-byte content.
        let content = [0xABu8; 16];
        (valid_full_dict(0x42, &content), content.to_vec())
    }

    #[test]
    fn validate_full_header_truncated_header_errors() {
        let (dict, _content) = build();
        let content_len = 16;
        let header_end = dict.len() - content_len;
        for cut in 9..header_end {
            let truncated = &dict[..cut];
            let Err(err) = validate(truncated) else {
                panic!("truncated header at {cut} must error");
            };
            assert!(matches!(err, Error::InvalidDictionary));
        }
    }

    #[test]
    fn validate_full_header_corrupt_repstart_errors() {
        let (dict, content) = build();
        let header_start = 8;
        let header = &dict[header_start..dict.len() - content.len()];
        let repstart_start = header_start + header.len() - 12;

        // rep[2] = 0 -> rep == 0 must error.
        let mut bad = dict.clone();
        bad[repstart_start + 8..repstart_start + 12].fill(0);
        let Err(err) = validate(&bad) else {
            panic!("validate must reject corrupt repStartValue");
        };
        assert_matches!(
            err,
            Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
        );

        // rep[0] = 1u32::MAX (> content_size) must error.
        let mut bad = dict.clone();
        bad[repstart_start..repstart_start + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let Err(err) = validate(&bad) else {
            panic!("validate must reject corrupt repStartValue");
        };
        assert_matches!(
            err,
            Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
        );

        // Content_size check: rep[1] = u32::MAX > content_size must error.
        let mut bad = dict.clone();
        bad[repstart_start + 4..repstart_start + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        let Err(err) = validate(&bad) else {
            panic!("validate must reject corrupt repStartValue");
        };
        assert_matches!(
            err,
            Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
        );
    }

    #[test]
    fn validate_full_header_all_too_short_errors() {
        // Only magic + dictID: no header bytes.
        let mut dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        dict.extend_from_slice(&0x42u32.to_le_bytes());
        let Err(err) = validate(&dict) else {
            panic!("validate must reject too-short header");
        };
        assert_matches!(
            err,
            Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
        );
    }

    #[test]
    fn build_content_rejects_tiny_and_empty() {
        assert_eq!(build_content(&[], 100), Vec::<u8>::new());
        assert_eq!(build_content(&[1u8; 7], 100), Vec::<u8>::new());
        assert_eq!(build_content(&[1u8; 64], 0), Vec::<u8>::new());
    }

    #[test]
    fn build_content_caps_output_at_max_size() {
        let data = b"hello world hello world hello world hello world hello world hello world hello world hello world";
        let small = build_content(data, 8);
        assert_ne!(small, Vec::<u8>::new());
        assert!(small.len() <= 8);
        let big = build_content(data, 64);
        assert_ne!(big, Vec::<u8>::new());
        assert!(big.len() <= 64);
    }

    #[test]
    fn collect_sample_no_matches_counts_literals() {
        // Unique bytes: no repeated 3-gram, so no sequences.
        let data: Vec<u8> = (0..=255).collect();
        let mut stats = TrainingStats::default();
        stats.collect_sample(&data);
        // Initial counts unchanged: no sequence was recorded.
        assert_eq!(stats.match_length_total(), 53);
        assert_eq!(stats.lit_length_total(), 36);
        // All bytes counted as literals: initial 1 per byte + 1 per occurrence.
        let lit_sum: u64 = stats.count_lit.iter().map(|&c| u64::from(c)).sum();
        assert_eq!(lit_sum, 512);
        // No sequences -> rep_offset untouched (initial 1 at indices 1,4,8).
        assert_eq!(stats.rep_offset[1], 1);
        assert_eq!(stats.rep_offset[4], 1);
        assert_eq!(stats.rep_offset[8], 1);
    }

    #[test]
    fn collect_sample_small_offset_rep_entry() {
        // Two short matches with offsets < MAX_REPOFFSET exercise the normal
        // rep_offset branch (indexed by offset, not reset to 0).
        let data: &[u8] = b"abcdefghijabcdefldefghijk";
        let mut stats = TrainingStats::default();
        stats.collect_sample(data);
        // Two sequences; bookkeeping increments small-offset entries.
        assert!(stats.match_length_total() > 53);
        assert!(stats.rep_offset[10] > 1);
        assert!(stats.rep_offset[14] >= 1);
    }

    #[test]
    fn sample_iterator_read_error_propagates() {
        struct ErrReader;
        impl io::Read for ErrReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read failed"))
            }
        }
        let items = vec![Ok(ErrReader)];
        let Err(err) = from_sample_iterator(items, 512) else {
            panic!("read failure must propagate");
        };
        assert!(err.to_string().contains("read failed"));
    }

    #[test]
    fn from_files_missing_file_errors() {
        let path = std::env::temp_dir().join(format!("rustdz-missing-{}.bin", std::process::id()));
        let Err(err) = from_files(vec![path], 512) else {
            panic!("missing file must error");
        };
        assert!(matches!(err, Error::Io(_) | Error::InvalidDictionary));
    }

    #[test]
    fn from_continuous_empty_sizes_errors() {
        let Err(err) = from_continuous(&[], &[], 256) else {
            panic!("empty sizes must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: sample sizes don't add up"
        );
    }

    #[test]
    fn from_samples_too_large_to_copy_errors() {
        // overflowing total length error path is already covered via from_continuous;
        // here assert from_samples passes a small-sample error through.
        let small = b"x";
        let Err(err) = from_samples(&[&small[..]], 256) else {
            panic!("tiny samples must error");
        };
        assert!(err.to_string().contains("not enough source"));
    }
}
