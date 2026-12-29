//! Decompression tests against fixtures produced by the zstd CLI (see
//! tests/data/README.md). Fixtures are committed, so this test does not
//! depend on zstd being installed.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::Cursor;
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use zstd::stream::functions::decode_all;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let mut out = String::with_capacity(64);
    for b in hasher.finalize() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decompresses_cli_fixtures_and_matches_manifest() {
    let dir = data_dir();
    let manifest = std::fs::read_to_string(dir.join("manifest.txt")).unwrap();
    assert_ne!(manifest.trim(), "", "manifest.txt is empty");

    for line in manifest.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 3, "malformed manifest line: {line}");
        let (name, original_sha, zst_sha) = (fields[0], fields[1], fields[2]);

        let zst = std::fs::read(dir.join(name)).unwrap();
        assert_eq!(sha256_hex(&zst), zst_sha, "{name}: .zst sha256 mismatch");

        let out = decode_all(Cursor::new(zst)).unwrap();
        assert_eq!(
            sha256_hex(&out),
            original_sha,
            "{name}: decompressed sha256 mismatch"
        );
    }
}
