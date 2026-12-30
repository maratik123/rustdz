//! `CCtx` lazy-rebuild, parameter and golden `compress_stream2` tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;
use std::path::PathBuf;

use rustdz::Error;
use rustdz::cancel::NeverCancelled;
use rustdz::parameters::CParameter;
use zstd_c_compat::{CCtx, EndDirective};

fn kind0(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect()
}

fn kind2(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| {
            if i % 97 == 0 {
                b'X'
            } else {
                b'a' + u8::try_from(i % 23).unwrap_or(0)
            }
        })
        .collect()
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../tests/data/compressStream2/{name}")),
    )
    .unwrap()
}

fn run_stream(
    cc: &mut CCtx<'_, NeverCancelled>,
    steps: &[(usize, EndDirective)],
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut dst = vec![0u8; 1 << 20];
    let mut off = 0usize;
    for &(len, dir) in steps {
        let r = cc
            .compress_stream2(&data[off..off + len], &mut dst, dir)
            .unwrap();
        assert_eq!(r.consumed, len);
        assert_eq!(r.remaining, 0);
        out.extend_from_slice(&dst[..r.produced]);
        off += len;
    }
    assert_eq!(off, data.len());
    out
}

#[test]
fn golden_cont1000_unknown() {
    let data = kind0(5000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    let steps = [
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::End),
    ];
    assert_eq!(
        run_stream(&mut cc, &steps, &data),
        fixture("cont1000-unknown-l3.zst")
    );
}

#[test]
fn golden_flush1000_pledged() {
    let data = kind0(5000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder()
        .pledged(Some(5000))
        .build(NeverCancelled);
    let steps = [
        (1000, EndDirective::Flush),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::End),
    ];
    assert_eq!(
        run_stream(&mut cc, &steps, &data),
        fixture("flush1000-pledged-l3.zst")
    );
}

#[test]
fn golden_checksum_flush1000() {
    let data = kind0(5000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder()
        .pledged(Some(5000))
        .with_checksum(true)
        .build(NeverCancelled);
    let steps = [
        (1000, EndDirective::Flush),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::End),
    ];
    assert_eq!(
        run_stream(&mut cc, &steps, &data),
        fixture("checksum-flush1000-pledged-l3.zst")
    );
}

#[test]
fn golden_maxblock4096_via_set_parameter() {
    let data = kind0(20000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder()
        .pledged(Some(20000))
        .build(NeverCancelled);
    assert_eq!(
        cc.set_parameter(CParameter::MaxBlockSize(4096)).unwrap(),
        4096
    );
    let steps = [
        (4096, EndDirective::Continue),
        (4096, EndDirective::Continue),
        (4096, EndDirective::Continue),
        (4096, EndDirective::Continue),
        (3616, EndDirective::End),
    ];
    assert_eq!(
        run_stream(&mut cc, &steps, &data),
        fixture("maxblock4096-cont-pledged-l3.zst")
    );
}

#[test]
fn golden_cont50k_hint200000() {
    let data = kind2(200_000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder()
        .src_size_hint(200_000)
        .build(NeverCancelled);
    let steps = [
        (50_000, EndDirective::Continue),
        (50_000, EndDirective::Continue),
        (50_000, EndDirective::Continue),
        (50_000, EndDirective::End),
    ];
    assert_eq!(
        run_stream(&mut cc, &steps, &data),
        fixture("cont50k-unknown-hint200000-l3.zst")
    );
}

#[test]
fn stored_parameter_round_trip() {
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    assert_eq!(
        cc.get_parameter(CParameter::StableInBuffer(false)).unwrap(),
        0
    );
    assert_eq!(
        cc.set_parameter(CParameter::StableInBuffer(true)).unwrap(),
        1
    );
    assert_eq!(
        cc.get_parameter(CParameter::StableInBuffer(true)).unwrap(),
        1
    );
    assert_eq!(
        cc.set_parameter(CParameter::SrcSizeHint(1000)).unwrap(),
        1000
    );
    assert_eq!(cc.get_parameter(CParameter::SrcSizeHint(0)).unwrap(), 1000);
    assert_eq!(
        cc.set_parameter(CParameter::StableOutBuffer(true)).unwrap(),
        1
    );
    assert_eq!(
        cc.get_parameter(CParameter::StableOutBuffer(false))
            .unwrap(),
        1
    );
    assert_matches!(
        cc.set_parameter(CParameter::MaxBlockSize(512)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: max block size out of bounds"
    );
}

#[test]
fn general_parameter_round_trip_and_rebuild() {
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    assert_eq!(
        cc.set_parameter(CParameter::CompressionLevel(5)).unwrap(),
        5
    );
    assert_eq!(
        cc.get_parameter(CParameter::CompressionLevel(3)).unwrap(),
        5
    );
    assert_eq!(cc.set_parameter(CParameter::HashLog(12)).unwrap(), 12);
    assert_eq!(cc.get_parameter(CParameter::HashLog(0)).unwrap(), 12);
    assert_eq!(cc.set_parameter(CParameter::ChecksumFlag(true)).unwrap(), 1);
    assert_eq!(
        cc.get_parameter(CParameter::ChecksumFlag(false)).unwrap(),
        1
    );
    // Rebuild after reset picks up the new level/checksum.
    cc.reset_session_only();
    let data = kind0(1000);
    let mut dst = vec![0u8; 1 << 20];
    let r = cc
        .compress_stream2(&data, &mut dst, EndDirective::End)
        .unwrap();
    assert_eq!(r.consumed, 1000);
    assert_eq!(
        rustdz::bulk::decompress(&dst[..r.produced], 1000).unwrap(),
        data
    );
}

#[test]
fn pledged_mismatch_at_end_errors() {
    let data = kind0(2000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder()
        .pledged(Some(5000))
        .build(NeverCancelled);
    let mut dst = vec![0u8; 64];
    cc.compress_stream2(&data[..1000], &mut dst, EndDirective::Continue)
        .unwrap();
    assert_matches!(
        cc.compress_stream2(&data[1000..], &mut dst, EndDirective::End),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size"
    );
}

#[test]
fn sizeof_cctx_before_and_after() {
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    let before = cc.sizeof_cctx();
    assert!(before > 0);
    let data = kind0(1000);
    let mut dst = vec![0u8; 1 << 20];
    cc.compress_stream2(&data, &mut dst, EndDirective::End)
        .unwrap();
    assert!(cc.sizeof_cctx() >= before);
}
