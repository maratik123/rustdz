//! Ported upstream `playTests.sh` practical round-trip scenarios
//! (group 5 of 4.4).
//!
//! Only the practical subset is ported: the `roundTripTest` /
//! `fileRoundTripTest` calls at playTests.sh:964-970 (advanced
//! `--zstd=` parameters), 1632-1665 (basic sizes / levels, `--long`
//! single-thread, MT `-T`), and 1794-1802 (`--long=29` / `--long=30`
//! with `-P50`). The multi-GB groups at playTests.sh:1945-1994
//! (`-g270000000` … `-g5000000000`) are N-A in CI by definition and
//! are recorded as excluded, not ported; no multi-GB test is run.
//!
//! Mapping (CLI -> rustdz public API):
//! - `-g#K` / `-g#M`: `# * 1024` / `# * 1024 * 1024` bytes
//!   (datagencli.c: `KB`/`MB` shifts); no `-g` is the datagen
//!   default `64 KiB + 1`. `-P50` is `mixed_data(0.5, len)`; the
//!   datagen default (lorem text) is approximated in spirit by the
//!   same deterministic `mixed_data(0.5, len)`.
//! - No level (`zstd -v`) is the default level 3; a bare level is
//!   `Compressor::new(level)` / `Encoder::new(writer, level)`.
//! - `--zstd=` short and long names map to `CParameter` variants;
//!   C `strategy` is 1-based (`ZSTD_fast = 1` … `ZSTD_btultra2 = 9`),
//!   rustdz `Strategy` is 0-based, so `strat=6` is `BtLazy2` and
//!   `strat=9` is `BtUltra2`.
//! - `--single-thread` is the bulk / stream default (no
//!   `multithread()` call); `-T0` is `multithread(Some(0))` (auto),
//!   `-T2` / `--threads=2` is `multithread(Some(2))`, `--split=1M`
//!   is `CParameter::JobSize(1 MiB)`.
//! - `--long` is `EnableLongDistanceMatching(true)` plus
//!   `WindowLog(27)` (zstdcli.c `g_defaultMaxWindowLog`); `--long=#`
//!   sets `WindowLog(#)` instead. `--long` only sets the window log
//!   when `--zstd=` did not already set it, so `--long=29 --zstd=wlog=28`
//!   keeps `WindowLog(28)`.
//! - `roundTripTest` is the bulk API; `fileRoundTripTest` is the
//!   stream `Encoder` / `WriteDecoder` path.
//! - `--memory=` (decompression side in the `roundTripTest` `$4`
//!   argument) and `--auto-threads=physical` / `logical` have no
//!   rustdz API and do not affect the round-trip; they are recorded
//!   as N-A. The 1797-1800 variants differ only on the decompression
//!   side, so the compression side (`--long=29`, optionally
//!   `wlog=28`) is ported once per distinct compression setting.
//! - `--ultra` only permits levels > 19, already covered by
//!   `Compressor::new(22)`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

use std::io::Write;
use zstd::bulk::{Compressor, Decompressor};
use zstd::parameters::{CParameter, Strategy};
use zstd::stream::EncoderParamsView;
use zstd::stream::write::{Decoder as WriteDecoder, Encoder};

fn kb(n: usize) -> usize {
    n * 1024
}

fn mb(n: usize) -> usize {
    n * 1024 * 1024
}

fn play_data(len: usize) -> Vec<u8> {
    if len == 0 {
        vec![]
    } else {
        datagen::mixed_data(0.5, len)
    }
}

fn bulk_roundtrip(
    level: i32,
    len: usize,
    params: &[CParameter],
    workers: Option<u32>,
    label: &str,
) {
    let data = play_data(len);
    let mut c = Compressor::new(level).unwrap();
    for param in params {
        c.set_parameter(*param).unwrap();
    }
    if let Some(n) = workers {
        c.multithread(Some(n));
    }
    let frame = c.compress(&data).unwrap();
    let mut d = Decompressor::default();
    let out = d.decompress(&frame, data.len()).unwrap();
    assert_eq!(out, data, "{label}: bulk round-trip failed");
}

fn stream_roundtrip(level: i32, len: usize, params: &[CParameter], label: &str) {
    let data = play_data(len);
    let mut enc = Encoder::new(Vec::new(), level).unwrap();
    for param in params {
        enc.set_parameter(*param).unwrap();
    }
    enc.write_all(&data).unwrap();
    let frame = enc.finish().unwrap();
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, data, "{label}: stream round-trip failed");
}

fn long_params(window_log: u32) -> Vec<CParameter> {
    vec![
        CParameter::EnableLongDistanceMatching(true),
        CParameter::WindowLog(window_log),
    ]
}

// playTests.sh:964-970 — advanced compression parameters.

#[test]
fn advanced_params_512k_default_and_strategy_overrides() {
    // `roundTripTest -g512K` (default level 3, no parameters).
    bulk_roundtrip(3, kb(512), &[], None, "g512K default");
    // `roundTripTest -g512K " --zstd=mml=3,tlen=48,strat=6"`.
    bulk_roundtrip(
        3,
        kb(512),
        &[
            CParameter::MinMatch(3),
            CParameter::TargetLength(48),
            CParameter::Strategy(Strategy::BtLazy2),
        ],
        None,
        "g512K mml=3,tlen=48,strat=6",
    );
    // `roundTripTest -g512K " --zstd=strat=6,wlog=23,clog=23,hlog=22,slog=6"`.
    bulk_roundtrip(
        3,
        kb(512),
        &[
            CParameter::Strategy(Strategy::BtLazy2),
            CParameter::WindowLog(23),
            CParameter::ChainLog(23),
            CParameter::HashLog(22),
            CParameter::SearchLog(6),
        ],
        None,
        "g512K strat=6,wlog=23,clog=23,hlog=22,slog=6",
    );
    // `roundTripTest -g512K " --zstd=windowLog=23,chainLog=23,hashLog=22,searchLog=6,minMatch=3,targetLength=48,strategy=6"`.
    bulk_roundtrip(
        3,
        kb(512),
        &[
            CParameter::WindowLog(23),
            CParameter::ChainLog(23),
            CParameter::HashLog(22),
            CParameter::SearchLog(6),
            CParameter::MinMatch(3),
            CParameter::TargetLength(48),
            CParameter::Strategy(Strategy::BtLazy2),
        ],
        None,
        "g512K long-named windowLog=23,...,strategy=6",
    );
}

#[test]
fn advanced_params_512k_long_ldm_params() {
    // `roundTripTest -g512K " --single-thread --long --zstd=ldmHashLog=20,ldmMinMatch=64,ldmBucketSizeLog=1,ldmHashRateLog=7"`.
    bulk_roundtrip(
        3,
        kb(512),
        &[
            CParameter::EnableLongDistanceMatching(true),
            CParameter::WindowLog(27),
            CParameter::LdmHashLog(20),
            CParameter::LdmMinMatch(64),
            CParameter::LdmBucketSizeLog(1),
            CParameter::LdmHashRateLog(7),
        ],
        None,
        "g512K --long ldmHashLog=20,ldmMinMatch=64,ldmBucketSizeLog=1,ldmHashRateLog=7",
    );
    // `roundTripTest -g512K " --single-thread --long --zstd=lhlog=20,lmml=64,lblog=1,lhrlog=7"`.
    bulk_roundtrip(
        3,
        kb(512),
        &[
            CParameter::EnableLongDistanceMatching(true),
            CParameter::WindowLog(27),
            CParameter::LdmHashLog(20),
            CParameter::LdmMinMatch(64),
            CParameter::LdmBucketSizeLog(1),
            CParameter::LdmHashRateLog(7),
        ],
        None,
        "g512K --long lhlog=20,lmml=64,lblog=1,lhrlog=7",
    );
    // `roundTripTest -g64K "19 --zstd=strat=9"` (btultra2).
    bulk_roundtrip(
        19,
        kb(64),
        &[CParameter::Strategy(Strategy::BtUltra2)],
        None,
        "g64K level 19 strat=9",
    );
}

// playTests.sh:1632-1641 — basic round-trip tests.

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn basic_sizes_default_level3() {
    // `roundTripTest` (datagen default: 64 KiB + 1, level 3).
    bulk_roundtrip(3, kb(64) + 1, &[], None, "default size");
    // `roundTripTest -g15K`, `-g127K`, `-g255K`, `-g522K` (level 3).
    for (len, label) in [
        (kb(15), "g15K"),
        (kb(127), "g127K"),
        (kb(255), "g255K"),
        (kb(522), "g522K"),
    ] {
        bulk_roundtrip(3, len, &[], None, label);
    }
    // `fileRoundTripTest -g500K` (level 3, stream path).
    stream_roundtrip(3, kb(500), &[], "file g500K");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn basic_levels_at_517k() {
    // `roundTripTest -g519K 6` (greedy), `-g517K 16` (btlazy2),
    // `-g516K 19` (btopt).
    for (len, level, label) in [
        (kb(519), 6, "g519K level 6"),
        (kb(517), 16, "g517K level 16"),
        (kb(516), 19, "g516K level 19"),
    ] {
        bulk_roundtrip(level, len, &[], None, label);
    }
}

// playTests.sh:1644-1653 — long distance matching, single-thread.

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn long_single_thread_levels() {
    // `roundTripTest -g0 "2 --single-thread --long"` (empty input).
    bulk_roundtrip(2, 0, &long_params(27), None, "g0 level 2 --long");
    // `roundTripTest -g0 " --single-thread --long"` (level 3, empty input).
    bulk_roundtrip(3, 0, &long_params(27), None, "g0 level 3 --long");
    // `roundTripTest -g1000K "1 --single-thread --long"`,
    // `-g517K "6 --single-thread --long"`, `-g516K "16 --single-thread --long"`,
    // `-g518K "19 --single-thread --long"`, `-g2M "22 --single-thread --ultra --long"`.
    for (len, level, label) in [
        (kb(1000), 1, "g1000K level 1 --long"),
        (kb(517), 6, "g517K level 6 --long"),
        (kb(516), 16, "g516K level 16 --long"),
        (kb(518), 19, "g518K level 19 --long"),
        (mb(2), 22, "g2M level 22 --long"),
    ] {
        bulk_roundtrip(level, len, &long_params(27), None, label);
    }
    // `roundTripTest -g9M "2 --single-thread --long"`.
    bulk_roundtrip(2, mb(9), &long_params(27), None, "g9M level 2 --long");
    // `fileRoundTripTest -g5M "3 --single-thread --long"` (stream path).
    stream_roundtrip(3, mb(5), &long_params(27), "file g5M level 3 --long");
    // `roundTripTest -g96K "5 --single-thread"` (no --long).
    bulk_roundtrip(5, kb(96), &[], None, "g96K level 5 --single-thread");
}

// playTests.sh:1657-1665 — zstdmt round-trip tests.

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mt_roundtrips() {
    // `roundTripTest -g4M "1 -T0"` (auto threads).
    bulk_roundtrip(1, mb(4), &[], Some(0), "g4M level 1 -T0");
    // `roundTripTest -g8M "3 -T2"`, `roundTripTest -g8000K "2 --threads=2"`.
    bulk_roundtrip(3, mb(8), &[], Some(2), "g8M level 3 -T2");
    bulk_roundtrip(2, kb(8000), &[], Some(2), "g8000K level 2 --threads=2");
    // `roundTripTest -g8M "3 --long=24 -T2"`.
    bulk_roundtrip(
        3,
        mb(8),
        &long_params(24),
        Some(2),
        "g8M level 3 --long=24 -T2",
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn mt_split_job_size_roundtrip() {
    // `fileRoundTripTest -g4M "19 -T2 --split=1M"`: MT with
    // `CParameter::JobSize(1 MiB)` (bulk MT path; the file variant
    // differs only in the CLI file handling).
    bulk_roundtrip(
        19,
        mb(4),
        &[CParameter::JobSize(1 << 20)],
        Some(2),
        "file g4M level 19 -T2 --split=1M",
    );
}

// playTests.sh:1797-1802 — `--long=29` / `--long=30` with `-P50`.

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn long_29_and_30_p50() {
    // `roundTripTest -g1M -P50 "1 --single-thread --long=29"`.
    bulk_roundtrip(
        1,
        mb(1),
        &long_params(29),
        None,
        "g1M -P50 level 1 --long=29",
    );
    // `roundTripTest -g1M -P50 "1 --single-thread --long=29 --zstd=wlog=28"`
    // (`--long` keeps the explicit `wlog=28`).
    bulk_roundtrip(
        1,
        mb(1),
        &[
            CParameter::EnableLongDistanceMatching(true),
            CParameter::WindowLog(28),
        ],
        None,
        "g1M -P50 level 1 --long=29 --zstd=wlog=28",
    );
    // `roundTripTest -g1M -P50 "1 --single-thread --long=30"`.
    bulk_roundtrip(
        1,
        mb(1),
        &long_params(30),
        None,
        "g1M -P50 level 1 --long=30",
    );
    // `roundTripTest -g1M -P50 "1 --single-thread --long=30 --zstd=wlog=29"`.
    bulk_roundtrip(
        1,
        mb(1),
        &[
            CParameter::EnableLongDistanceMatching(true),
            CParameter::WindowLog(29),
        ],
        None,
        "g1M -P50 level 1 --long=30 --zstd=wlog=29",
    );
}
