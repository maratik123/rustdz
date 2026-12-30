//! Ported upstream fuzzer.c bound/parameter scenarios (sub-batch 2a of 4.4).
//!
//! Scenarios: `test_compressBound` / `test_decompressBound` (spirit, via
//! `compress_bound` and `Decompressor::upper_bound` / `decompressed_size`),
//! `FUZ_writeContentSizeFrame` + `test_decompressBoundOverflow`,
//! `test_setCParams` (via `set_parameter`), and
//! `test_targetCBlockSize_dstCapacity`.
//!
//! Where C returns a sentinel (`ZSTD_CONTENTSIZE_ERROR` / `ZSTD_CONTENTSIZE_UNKNOWN`)
//! rustdz's `Option` API maps it to `None`. Where C's `decompressBound` uses the
//! worst-case `nbBlocks * min(window, BLOCKSIZE_MAX)` for unknown-size frames,
//! rustdz's `upper_bound` deliberately sums regenerated block sizes instead
//! (see `Decompressor::upper_bound` docs); those sub-cases are asserted with
//! rustdz semantics and marked as divergences, not C values.
//!
//! N-A (no public API in rustdz; evidence by grep of `src/`):
//! `test_blockSplitter_longLengthBoundaries` (`ZSTD_deriveSeqStoreChunk` /
//! internal `SeqStore_t`), `test_blockSplitter_incompressibleExpansionProtection`
//! (no `CParameter::BlockSplitterLevel`), `test_blockSplitLimit` (no sequence
//! producer / `splitAfterSequences`), `test_get1BlockSummary` and
//! `test_convertSequences_noRepcodes` (internal only).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

use std::assert_matches;
use std::io::Write;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::parameters::CParameter;
use zstd::stream::EncoderParamsView;

#[cfg(target_pointer_width = "64")]
const CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
#[cfg(target_pointer_width = "64")]
const CONTENTSIZE_ERROR: u64 = u64::MAX - 1;
#[cfg(target_pointer_width = "64")]
const MAX_BOUND: u64 = CONTENTSIZE_ERROR - 1;

/// C `FUZ_contentSizeFrame`: magic + descriptor 0xE0 (FCS flag, single
/// segment, 8-byte FCS) + 8-byte FCS field + empty raw last block.
#[cfg(target_pointer_width = "64")]
const CONTENT_SIZE_FRAME: [u8; 16] = [
    0x28, 0xB5, 0x2F, 0xFD, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x00, 0x00,
];

#[cfg(target_pointer_width = "64")]
fn write_content_size_frame(out: &mut [u8], content_size: u64) {
    out.copy_from_slice(&CONTENT_SIZE_FRAME);
    out[5..13].copy_from_slice(&content_size.to_le_bytes());
}

#[cfg(target_pointer_width = "64")]
fn frame_with_content_size(content_size: u64) -> Vec<u8> {
    let mut out = vec![0u8; CONTENT_SIZE_FRAME.len()];
    write_content_size_frame(&mut out, content_size);
    out
}

#[cfg(target_pointer_width = "64")]
fn skippable_frame() -> Vec<u8> {
    // C `skippable`: magic 0x184D2A50 (LE bytes) + 4-byte size 0.
    vec![0x50, 0x2A, 0x4D, 0x18, 0, 0, 0, 0]
}

#[cfg(target_pointer_width = "64")]
fn unknown_size_frame() -> Vec<u8> {
    // C `unknownSize`: descriptor 0x00 (no FCS), window byte 0 (1024),
    // empty raw last block.
    vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x01, 0x00, 0x00]
}

#[test]
fn compress_bound_powers_of_two_match_c_macro() {
    // C `test_compressBound`: `ZSTD_compressBound(w) == ZSTD_COMPRESSBOUND(w)`
    // for `w = 1 << s`, `s` in 0..30.
    for s in 0..30 {
        let w = 1usize << s;
        let expected = w
            + (w >> 8)
            + if w < 128 << 10 {
                ((128 << 10) - w) >> 11
            } else {
                0
            };
        assert_eq!(zstd::compress_bound(w).unwrap(), expected, "w = 1 << {s}");
    }
    // The bound is a genuine bound: one-shot compression fits it.
    for len in [100, 1_000, 8_192, 32 * 1024] {
        let data = datagen::mixed_data(0.5, len);
        let compressed = Compressor::new(3).unwrap().compress(&data).unwrap();
        assert!(
            compressed.len() <= zstd::compress_bound(len).unwrap(),
            "compressed {len} bytes into {} > compress_bound",
            compressed.len()
        );
    }
}

#[test]
fn compress_bound_at_and_above_max_input_size_errors() {
    // C: `ZSTD_compressBound(ZSTD_MAX_INPUT_SIZE + 1)` is an error and the
    // macro returns 0 for any `size >= ZSTD_MAX_INPUT_SIZE`.
    #[cfg(target_pointer_width = "64")]
    const MAX_INPUT_SIZE: usize = 0xFF00_FF00_FF00_FF00;
    #[cfg(target_pointer_width = "32")]
    const MAX_INPUT_SIZE: usize = 0xFF00_FF00;
    assert_matches!(
        zstd::compress_bound(MAX_INPUT_SIZE + 1),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: input size exceeds ZSTD_MAX_INPUT_SIZE"
    );
    assert_matches!(
        zstd::compress_bound(MAX_INPUT_SIZE),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: input size exceeds ZSTD_MAX_INPUT_SIZE"
    );
}

#[test]
fn decompress_bound_with_recorded_content_size() {
    // C `test_decompressBound`, first case: "abcd" compressed with a size
    // field gives bound == 4.
    let compressed = Compressor::new(0).unwrap().compress(b"abcd").unwrap();
    assert_eq!(Decompressor::upper_bound(&compressed), Some(4));
    assert_eq!(zstd::decompressed_size(&compressed), Some(4));
}

#[test]
fn decompress_bound_without_content_size_uses_regenerated_sizes() {
    // C `test_decompressBound`, second case (empty stream, no size field):
    // C returns `ZSTD_BLOCKSIZE_MAX` (one block's worst case). rustdz's
    // `upper_bound` sums regenerated block sizes, so an empty frame gives 0
    // (documented divergence, not the C worst-case bound).
    let mut c = Compressor::new(0).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(false)).unwrap();
    let compressed = c.compress(&[]).unwrap();
    assert_eq!(zstd::decompressed_size(&compressed), None);
    assert_eq!(Decompressor::upper_bound(&compressed), Some(0));
    let out = Decompressor::default().decompress(&compressed, 0).unwrap();
    assert_eq!(out, []);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decompress_bound_many_flushed_frames_no_overflow() {
    // Scaled-down C `test_decompressBound`, third case: many 1-byte blocks
    // (C: 2^15 + 1 flushed blocks to overflow a 32-bit intermediate).
    // rustdz uses u64 accumulation and, with no content size, sums
    // regenerated sizes (256), not `nbBlocks * BLOCKSIZE_MAX` (C divergence).
    let mut buf = Vec::new();
    {
        let mut enc = zstd::stream::Encoder::new(&mut buf, 0).unwrap();
        enc.set_parameter(CParameter::ContentSizeFlag(false))
            .unwrap();
        for _ in 0..256 {
            enc.write_all(b"a").unwrap();
            enc.flush().unwrap();
        }
    }
    assert_eq!(Decompressor::upper_bound(&buf), Some(256));
    let out = Decompressor::default().decompress(&buf, 256).unwrap();
    assert_eq!(out, vec![b'a'; 256]);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn decompress_bound_overflow_sentinel_and_sum_cap() {
    // C `test_decompressBoundOverflow` over `FUZ_writeContentSizeFrame` frames.
    let first: u64 = 0xFFFF_FFFF_FFFF_FF00;
    assert_eq!(Decompressor::upper_bound(&[]), None);
    assert_eq!(
        Decompressor::upper_bound(&frame_with_content_size(MAX_BOUND)),
        Some(usize::try_from(MAX_BOUND).unwrap())
    );
    // Reserved sentinels map to `None` (C returns `CONTENTSIZE_ERROR`).
    assert_eq!(
        Decompressor::upper_bound(&frame_with_content_size(CONTENTSIZE_ERROR)),
        None
    );
    assert_eq!(
        Decompressor::upper_bound(&frame_with_content_size(CONTENTSIZE_UNKNOWN)),
        None
    );
    assert_eq!(
        Decompressor::upper_bound(&frame_with_content_size(first)),
        Some(usize::try_from(first).unwrap())
    );
    for tail in [0u64, 1, 0xFC, 0xFD, 0xFE, 0xFF, 0x100, 0x110] {
        let mut frames = frame_with_content_size(first);
        frames.extend_from_slice(&frame_with_content_size(tail));
        let expected = if tail <= MAX_BOUND - first {
            Some(usize::try_from(first + tail).unwrap())
        } else {
            None
        };
        assert_eq!(
            Decompressor::upper_bound(&frames),
            expected,
            "first + tail {tail:#x}"
        );
    }
    // Third addition uses the accumulated total, not the first size.
    let mut three = frame_with_content_size(first);
    three.extend_from_slice(&frame_with_content_size(0x80));
    three.extend_from_slice(&frame_with_content_size(0x7D));
    assert_eq!(
        Decompressor::upper_bound(&three),
        Some(usize::try_from(MAX_BOUND).unwrap())
    );
    three.truncate(2 * CONTENT_SIZE_FRAME.len());
    three.extend_from_slice(&frame_with_content_size(0x7E));
    assert_eq!(Decompressor::upper_bound(&three), None);

    // Skippable frames contribute zero, including at the largest result.
    let mut frames = frame_with_content_size(first);
    frames.extend_from_slice(&skippable_frame());
    frames.extend_from_slice(&frame_with_content_size(MAX_BOUND - first));
    assert_eq!(
        Decompressor::upper_bound(&frames),
        Some(usize::try_from(MAX_BOUND).unwrap())
    );
    let mut frames_overflow = frame_with_content_size(first);
    frames_overflow.extend_from_slice(&skippable_frame());
    frames_overflow.extend_from_slice(&frame_with_content_size(0x100));
    assert_eq!(Decompressor::upper_bound(&frames_overflow), None);
    assert_eq!(Decompressor::upper_bound(&skippable_frame()), Some(0));

    // Unknown-size frame: C `decompressBound` gives 1024 (1 block * window
    // 1024). rustdz sums regenerated sizes (0 for the empty raw block) —
    // documented divergence. The following two C cases differ accordingly:
    // C errors on the second, rustdz estimates `maxBound - 1023`.
    assert_eq!(zstd::decompressed_size(&unknown_size_frame()), None);
    assert_eq!(Decompressor::upper_bound(&unknown_size_frame()), Some(0));
    let mut mixed = frame_with_content_size(MAX_BOUND - 1024);
    mixed.extend_from_slice(&unknown_size_frame());
    assert_eq!(
        Decompressor::upper_bound(&mixed),
        Some(usize::try_from(MAX_BOUND - 1024).unwrap())
    );
    let mut mixed_overflow = frame_with_content_size(MAX_BOUND - 1023);
    mixed_overflow.extend_from_slice(&unknown_size_frame());
    assert_eq!(
        Decompressor::upper_bound(&mixed_overflow),
        Some(usize::try_from(MAX_BOUND - 1023).unwrap())
    );

    // Zero-sized frames remain valid; malformed trailing data does not.
    let mut zero_and_skippable = frame_with_content_size(0);
    zero_and_skippable.extend_from_slice(&skippable_frame());
    assert_eq!(Decompressor::upper_bound(&zero_and_skippable), Some(0));
    assert_eq!(
        Decompressor::upper_bound(&zero_and_skippable[..zero_and_skippable.len() - 1]),
        None
    );
    let mut trailing = zero_and_skippable.clone();
    trailing.push(0);
    assert_eq!(Decompressor::upper_bound(&trailing), None);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn decompressed_size_sentinel_fcs_is_none() {
    // Reserved FCS values are not a recorded size (C
    // `ZSTD_getFrameContentSize` returns ERROR / UNKNOWN).
    assert_eq!(
        zstd::decompressed_size(&frame_with_content_size(CONTENTSIZE_ERROR)),
        None
    );
    assert_eq!(
        zstd::decompressed_size(&frame_with_content_size(CONTENTSIZE_UNKNOWN)),
        None
    );
    assert_eq!(
        zstd::decompressed_size(&frame_with_content_size(MAX_BOUND)),
        Some(MAX_BOUND)
    );
}

#[test]
fn set_cparams_spirit_valid_then_window_log_99_rejected() {
    // C `test_setCParams`: `ZSTD_getCParams(1, 0, 0)` is valid, then
    // `windowLog = 99` must fail `ZSTD_CCtx_setCParams`. rustdz has no
    // `getCParams`/`setCParams`; the spirit is a valid level-1 compressor
    // rejecting `WindowLog(99)` via `set_parameter`.
    let mut c = Compressor::new(1).unwrap();
    assert_matches!(
        c.set_parameter(CParameter::WindowLog(99)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: invalid window log"
    );
    // Valid window logs still apply, and the failed set did not corrupt the
    // compressor.
    let max = if cfg!(target_pointer_width = "64") {
        31
    } else {
        30
    };
    c.set_parameter(CParameter::WindowLog(max)).unwrap();
    c.set_parameter(CParameter::WindowLog(0)).unwrap();
    let compressed = c.compress(b"abcd").unwrap();
    let out = Decompressor::default().decompress(&compressed, 4).unwrap();
    assert_eq!(out, b"abcd");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn target_cblock_size_dst_capacity_never_writes_past_capacity() {
    // C `test_targetCBlockSize_dstCapacity`: level 1, `targetCBlockSize`
    // 1340, every capacity 0..=compressBound(srcSize); a destination filled
    // with 0xA5 must keep the bytes at/after `capacity` untouched, errors
    // must be `dstSize_tooSmall` with `capacity < bound`, and successes
    // must decompress to the source.
    let src = datagen::mixed_data(0.5, 8 * 1024);
    let dst_allocation = 2 * zstd::compress_bound(8 * 1024).unwrap();
    let mut c = Compressor::new(1).unwrap();
    c.set_parameter(CParameter::TargetCBlockSize(1340)).unwrap();
    for src_size in [1300usize, 8 * 1024] {
        let bound = zstd::compress_bound(src_size).unwrap();
        for capacity in 0..=bound {
            let mut backing = vec![0xA5u8; dst_allocation];
            let result = c.compress_to_buffer(&src[..src_size], &mut backing[..capacity]);
            assert!(
                backing[capacity..].iter().all(|&b| b == 0xA5),
                "capacity {capacity} (srcSize {src_size}): byte at/after capacity overwritten"
            );
            match result {
                Err(Error::DestinationTooSmall) => {
                    assert!(
                        capacity < bound,
                        "capacity {capacity} (srcSize {src_size}) must be < bound {bound}"
                    );
                }
                Ok(c_size) => {
                    assert!(c_size <= capacity);
                    let out = Decompressor::default()
                        .decompress(&backing[..c_size], src_size)
                        .unwrap();
                    assert_eq!(
                        out,
                        src[..src_size],
                        "capacity {capacity} (srcSize {src_size})"
                    );
                }
                Err(e) => panic!("capacity {capacity} (srcSize {src_size}): unexpected error {e}"),
            }
        }
    }
}
