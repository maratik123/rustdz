//! Integration tests for the free training functions (Phase 4.3.4a).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::io::Cursor;
use zstd::Error;

// C `ZSTD_MAGIC_DICTIONARY` = 0xEC30A437, stored little-endian.
const MAGIC: u32 = 0xEC30_A437;

fn training_sample(seed: u8, len: usize) -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog ";
    let mut s = Vec::new();
    for i in 0..len {
        s.push(text[(i + usize::from(seed)) % text.len()]);
    }
    s
}

fn assert_valid_full_dict(dict: &[u8], max_size: usize) {
    assert!(dict.len() >= 256, "dict below ZDICT_DICTSIZE_MIN");
    assert!(dict.len() <= max_size, "dict exceeds max_size");
    assert_eq!(
        u32::from_le_bytes([dict[0], dict[1], dict[2], dict[3]]),
        MAGIC,
        "bad magic bytes"
    );
    let dict_id = u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]);
    assert_ne!(dict_id, 0, "bad dictId");
}

#[test]
fn from_continuous_returns_valid_dict() {
    let samples: Vec<Vec<u8>> = (0..4u8).map(|i| training_sample(i, 200)).collect();
    let data: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();
    let sizes: Vec<usize> = samples.iter().map(Vec::len).collect();
    let dict = zstd::dict::from_continuous(&data, &sizes, 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}

#[test]
fn from_samples_returns_valid_dict() {
    let samples: Vec<Vec<u8>> = (0..4u8).map(|i| training_sample(i, 200)).collect();
    let dict = zstd::dict::from_samples(&samples, 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}

#[test]
fn from_sample_iterator_returns_valid_dict() {
    let items: Vec<std::io::Result<Cursor<Vec<u8>>>> = (0..4u8)
        .map(|i| Ok::<Cursor<Vec<u8>>, std::io::Error>(Cursor::new(training_sample(i, 200))))
        .collect();
    let dict = zstd::dict::from_sample_iterator(items, 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}

#[test]
fn from_continuous_mismatched_sizes_errors() {
    let data = training_sample(0, 100);
    let err = zstd::dict::from_continuous(&data, &[10, 10], 1024).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidArgument(_) if err.to_string() == "invalid argument: sample sizes don't add up"
    );
}

#[test]
fn from_continuous_overflowing_sizes_errors() {
    // Sizes only add up by wrapping around (zstd-rs regression).
    let data = vec![0u8; 100];
    let err = zstd::dict::from_continuous(&data, &[usize::MAX - 99, 200], 1024).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidArgument(_) if err.to_string() == "invalid argument: sample sizes don't add up"
    );
}

#[test]
fn from_continuous_huge_max_size_errors() {
    let sample = training_sample(0, 512);
    let err = zstd::dict::from_continuous(&sample, &[sample.len()], usize::MAX).unwrap_err();
    assert_matches!(
        err,
        Error::OutOfMemory(_) if err.to_string()
            == "out of memory: memory allocation failed because the computed capacity exceeded the collection's maximum"
    );
}

#[test]
fn from_samples_huge_max_size_errors() {
    let sample = training_sample(0, 512);
    let err = zstd::dict::from_samples(&[&sample[..]], usize::MAX).unwrap_err();
    assert_matches!(
        err,
        Error::OutOfMemory(_) if err.to_string()
            == "out of memory: memory allocation failed because the computed capacity exceeded the collection's maximum"
    );
}

#[test]
fn from_sample_iterator_from_files_returns_valid_dict() {
    use std::io::Result;
    let dir = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    for i in 0..3u8 {
        let path = dir.path().join(format!("sample{i}.txt"));
        std::fs::write(&path, training_sample(i, 512)).unwrap();
        files.push(Result::<std::fs::File>::Ok(
            std::fs::File::open(&path).unwrap(),
        ));
    }
    let dict = zstd::dict::from_sample_iterator(files, 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}

#[test]
fn from_sample_iterator_named_tempfile_returns_valid_dict() {
    use std::io::{Seek, SeekFrom, Write};
    let mut files = Vec::new();
    for i in 0..2u8 {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&training_sample(i, 512)).unwrap();
        f.flush().unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        files.push(Ok::<_, std::io::Error>(f));
    }
    let dict = zstd::dict::from_sample_iterator(files, 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}

#[test]
fn from_files_returns_valid_dict() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for i in 0..3u8 {
        let path = dir.path().join(format!("sample{i}.txt"));
        std::fs::write(&path, training_sample(i, 512)).unwrap();
        paths.push(path);
    }
    let dict = zstd::dict::from_files(paths.iter(), 1024).unwrap();
    assert_valid_full_dict(&dict, 1024);
}
