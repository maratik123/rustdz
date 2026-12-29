//! Golden byte-exact audit for 13.6.4: `BtUltra`/`BtUltra2` with a dictionary
//! (`CDict` attach/copy, Raw two-stage `createCDict_advanced2` adjust, and
//! post-block split estimation against the previous block's `FSE` tables).
//!
//! Fixtures under `tests/data/audit/` are produced by the C reference
//! implementation (see `tests/data/scripts/generate-13-6.4.sh`), never by
//! rustdz. Text family: dict 4096 (`fill_text`, seed 0x5EED), input
//! `fill_text` seed 1, sizes 6144..262144, levels 3/5/9, strategies
//! BtUltra/BtUltra2, LDM on/off, W17. Prepared goldens use the
//! param-matched `ZSTD_createCDict_advanced`; Raw goldens use
//! `ZSTD_CCtx_loadDictionary`.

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

fn fill_text(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    const VOCAB: &[&[u8]] = &[
        b"alpha", b"beta", b"gamma", b"delta", b"epsilon", b"zeta", b"eta", b"theta", b"iota",
        b"kappa",
    ];
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(VOCAB[(rng.next_u64() % 10) as usize]);
        out.push(b' ');
    }
    out.truncate(n);
    out
}

fn encode_raw(input: &[u8], dict: &[u8], level: i32, strategy: Strategy, ldm: bool) -> Vec<u8> {
    let mut compressor = Compressor::with_dictionary(level, dict).unwrap();
    compressor.window_log(NonZeroU8::new(17)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(strategy))
        .unwrap();
    if ldm {
        compressor
            .set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

fn encode_prepared(
    input: &[u8],
    dict: &[u8],
    level: i32,
    strategy: Strategy,
    ldm: bool,
) -> Vec<u8> {
    let enc_dict = EncoderDictionary::try_copy(dict, level).unwrap();
    let mut compressor = Compressor::with_prepared_dictionary(&enc_dict).unwrap();
    compressor.window_log(NonZeroU8::new(17)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(strategy))
        .unwrap();
    if ldm {
        compressor
            .set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

fn check_case(kind: &str, level: i32, strategy: Strategy, n: usize, ldm: bool) {
    let dict = fill_text(&mut SplitMix64::seed_from_u64(0x5EED), 4096);
    let input = fill_text(&mut SplitMix64::seed_from_u64(1), n);
    let name = format!(
        "ultra-dict-{kind}-L{level}-S{}-N{n}-LDM{}.zst",
        match strategy {
            Strategy::BtUltra => 8,
            Strategy::BtUltra2 => 9,
            _ => unreachable!("ultra strategies only"),
        },
        i32::from(ldm)
    );
    let golden = std::fs::read(fixture_path(&name)).unwrap();
    let bytes = if kind == "prep" {
        encode_prepared(&input, &dict, level, strategy, ldm)
    } else {
        encode_raw(&input, &dict, level, strategy, ldm)
    };
    assert_eq!(
        bytes,
        golden,
        "{name}: got {} golden {}",
        bytes.len(),
        golden.len()
    );
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&golden, input.len()).unwrap(), input);
}

#[test]
fn ultra_dict_prepared_byte_exact() {
    for level in [3, 5, 9] {
        for strategy in [Strategy::BtUltra, Strategy::BtUltra2] {
            for n in [6144, 8192, 16384, 32768, 65536, 131_072, 262_144] {
                for ldm in [false, true] {
                    check_case("prep", level, strategy, n, ldm);
                }
            }
        }
    }
}

#[test]
fn ultra_dict_raw_byte_exact() {
    for level in [3, 5, 9] {
        for strategy in [Strategy::BtUltra, Strategy::BtUltra2] {
            for n in [6144, 8192, 16384, 32768, 65536, 131_072, 262_144] {
                for ldm in [false, true] {
                    check_case("raw", level, strategy, n, ldm);
                }
            }
        }
    }
}
