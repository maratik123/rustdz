//! Golden byte-exact audit for 13.6.2: `seed_prefix` LDM fill for Prepared
//! dictionaries (`BtOpt`, W17, LDM on/off).
//!
//! Fixtures under `tests/data/audit/` are produced by the C reference
//! implementation (see `tests/data/scripts/generate-13-6.2.sh`), never by
//! rustdz. Decoy family: dict = 64-byte pattern repeated (4096 bytes);
//! input = decoys sharing the first 4 pattern bytes but differing in the
//! 64-byte window, then 20 pattern repeats, then `SplitMix64` seed 1 filler.
//! Prepared goldens use the param-matched `ZSTD_createCDict_advanced`
//! (like 13.6.3): C never fills the LDM hash table for a `CDict` path
//! (`loadDictionaryContent` with `ls = NULL` at `CDict` creation; attach/copy
//! never fills the `CCtx` LDM state), so the LDM-on cases pin
//! `fill_ldm_dict = false` for Prepared. The LDM-off cases are controls.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;
use std::num::NonZeroU8;
use std::path::Path;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::EncoderDictionary;
use zstd::parameters::{CParameter, Strategy};

fn fixture_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../tests/data/audit/{name}"))
}

fn pattern() -> [u8; 64] {
    let mut p = [0u8; 64];
    for (i, byte) in p.iter_mut().enumerate() {
        *byte = u8::try_from((i * 37 + 11) % 256).unwrap();
    }
    p
}

fn make_dict() -> Vec<u8> {
    let p = pattern();
    (0..4096).map(|i| p[i % 64]).collect()
}

fn make_input(n: usize) -> Vec<u8> {
    let p = pattern();
    let mut input = Vec::with_capacity(n);
    let mut decoy_bytes = (n * 3) / 4;
    decoy_bytes = (decoy_bytes / 64) * 64;
    for k in 0..(decoy_bytes / 64) {
        input.extend_from_slice(&p[..4]);
        for j in 0..60usize {
            input.push(u8::try_from((k * 31 + j * 17 + 7) % 256).unwrap());
        }
    }
    for _ in 0..20 {
        input.extend_from_slice(&p);
    }
    let mut rng = SplitMix64::seed_from_u64(1);
    while input.len() < n {
        input.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    input.truncate(n);
    input
}

fn encode_prepared(input: &[u8], dict: &[u8], level: i32, ldm: bool) -> Vec<u8> {
    let enc_dict = EncoderDictionary::try_copy(dict, level).unwrap();
    let mut compressor = Compressor::with_prepared_dictionary(&enc_dict).unwrap();
    compressor.window_log(NonZeroU8::new(17)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(Strategy::BtOpt))
        .unwrap();
    if ldm {
        compressor
            .set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

#[test]
fn btopt_prepared_decoy_ldm_byte_exact() {
    let dict = make_dict();
    for level in [3, 5, 9] {
        for n in [8192usize, 32_768, 131_072] {
            let input = make_input(n);
            for ldm in [false, true] {
                let name = format!("btopt-decoy-prep-L{level}-N{n}-LDM{}.zst", i32::from(ldm));
                let golden = std::fs::read(fixture_path(&name)).unwrap();
                let bytes = encode_prepared(&input, &dict, level, ldm);
                assert_eq!(
                    bytes,
                    golden,
                    "{name}: got {} golden {}",
                    bytes.len(),
                    golden.len()
                );
                let mut d = Decompressor::with_dictionary(&dict).unwrap();
                assert_eq!(d.decompress(&golden, n).unwrap(), input);
            }
        }
    }
}
