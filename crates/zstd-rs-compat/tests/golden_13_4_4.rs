//! Golden byte-exact proof for 4.4 (`BtLazy2` multi-block rep persistence).
//!
//! The fixtures (`btlazy2-mixed-655384-l1.zst` / `-l3.zst`) are produced by
//! the C reference implementation (see `tests/data/scripts/generate-13-4.4.sh`):
//! `datagen::mixed_data(0.5, 655_384)` (`SplitMix64` seed 0x5EED, `_p_seed`
//! ignored), no dictionary, `nbWorkers=0`, explicit strategy `BtLazy2` (6),
//! levels 1 and 3. The input spans five full 128 KiB blocks plus a 24-byte
//! sixth block; the sixth block's first sequence is a repcode whose offset
//! must be resolved against the previous block's rep history, not a reset
//! `RepHistory::new()`. Before the fix, rustdz reset `rep`/`next_to_update` and
//! cleared the hash/chain tables per block in `plain_arm`, so the sixth
//! block decoded 5 bytes incorrectly at offset 655363.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

use std::path::Path;
use zstd::bulk::{Compressor, decompress};
use zstd::parameters::{CParameter, Strategy};

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btlazy2_mixed_655384_l1_byte_exact() {
    let input = datagen::mixed_data(0.5, 655_384);
    let golden = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/data/audit/btlazy2-mixed-655384-l1.zst"),
    )
    .unwrap();
    let mut compressor = Compressor::new(1).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::BtLazy2))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "btlazy2-mixed-655384-l1.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btlazy2_mixed_655384_l3_byte_exact() {
    let input = datagen::mixed_data(0.5, 655_384);
    let golden = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/data/audit/btlazy2-mixed-655384-l3.zst"),
    )
    .unwrap();
    let mut compressor = Compressor::new(3).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::BtLazy2))
        .unwrap();
    let bytes = compressor.compress(&input).unwrap();
    assert_eq!(
        bytes,
        golden,
        "btlazy2-mixed-655384-l3.zst: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    assert_eq!(decompress(&golden, input.len()).unwrap(), input);
}
