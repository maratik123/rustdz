//! Byte-exact golden test: stream encoder on an empty input must emit the
//! same frame bytes as the C reference implementation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::Read;
use std::num::NonZeroU8;

use zstd::stream::write::Encoder;

const EMPTY_L3_W17: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/parity/empty-l3-w17.zst"
));

const EMPTY_L3_W17_SHA256: &str =
    "6fb8543883dafcc2ed0934866b8b3f775231f5b0933add08bf502e9e84944cbd";

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut h = Sha256::new();
    h.update(data);
    let digest = h.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[test]
fn golden_empty_stream_frame_byte_exact() {
    let bytes = EMPTY_L3_W17;
    assert_eq!(
        sha256_hex(bytes),
        EMPTY_L3_W17_SHA256,
        "fixture changed unexpectedly"
    );

    let mut encoder = Encoder::new(Vec::new(), 3).unwrap();
    encoder.window_log(Some(NonZeroU8::new(17).unwrap()));
    let out = encoder.finish().unwrap();
    assert_eq!(
        out, bytes,
        "stream encoder empty frame must byte-match the C-reference golden"
    );
}

#[test]
fn golden_empty_stream_frame_decodes_via_stream() {
    let bytes = EMPTY_L3_W17;
    let mut decoder = zstd::stream::read::Decoder::new(std::io::Cursor::new(bytes));
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap();
    assert_eq!(out, [], "empty frame must decode to zero bytes");
}

#[test]
fn golden_empty_stream_frame_decodes_via_bulk() {
    let bytes = EMPTY_L3_W17;
    let out = zstd::bulk::decompress(bytes, 0).unwrap();
    assert_eq!(out, [], "empty frame must decode to zero bytes");
}
