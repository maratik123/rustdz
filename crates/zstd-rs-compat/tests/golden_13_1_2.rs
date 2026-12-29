//! Golden byte-exact proof for 13.1.2: superblock `write_entropy=true` at the
//! `op - seqHead == 4` boundary.
//!
//! The fixture (`superblock-write-entropy-seqhead4-l3.zst`) is produced by the
//! C reference implementation (see `tests/data/scripts/generate-13-1.2.sh`):
//! 16 bytes of `b'A'`, level 3, `targetCBlockSize` 1024. The first (only)
//! sub-block has a single sequence with Basic LL/OF/ML tables
//! (`fseTablesSize == 0`) and a 3-byte bitstream, so
//! `op - seqHead == 1 + 0 + 3 == 4`: the `dst.len() - seq_head_pos < 4`
//! guard in `compress_sub_block_sequences` must accept, not decline.
//! Declining would fall back to a raw block; the golden bytes pin the
//! accepted compressed form (seqHead `0x00`, Basic types, not repeat).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::path::Path;
use zstd::bulk::{Compressor, decompress};
use zstd::parameters::CParameter;

#[test]
fn superblock_write_entropy_seqhead_plus_4_byte_exact() {
    let input = vec![b'A'; 16];
    let golden = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/data/audit/superblock-write-entropy-seqhead4-l3.zst"),
    )
    .unwrap();
    let mut compressor = Compressor::new(3).unwrap();
    compressor
        .set_parameter(CParameter::TargetCBlockSize(1024))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "superblock-write-entropy-seqhead4-l3.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}
