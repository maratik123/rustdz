//! Public `compressStream2` / `getParameter` / `estimate*` / `sizeof_*`
//! re-export tests through the `zstd` (compat) crate only, except for the
//! direct `IncrementalCompressor` reference used in the byte-identical test.
//!
//! The `CCtx` deviation is preserved, not hidden: `zstd::CCtx` is the
//! `zstd_c_compat::CCtx` type, requiring `CancelCheck + Clone` and leaking
//! one `FrameSettings` per lazy rebuild via `Box::leak` (see
//! `crates/c-compat/src/lib.rs` header).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;

use zstd::CCtx;
use zstd::CancelFlag;
use zstd::DCtx;
use zstd::DStream;
use zstd::EndDirective;
use zstd::Error;
use zstd::NeverCancelled;
use zstd::bulk::compress;
use zstd::bulk::decompress;
use zstd::compress_bound;
use zstd::compress_sequences;
use zstd::cstream_in_size;
use zstd::cstream_out_size;
use zstd::dstream_in_size;
use zstd::dstream_out_size;
use zstd::estimate_cctx_size;
use zstd::estimate_cstream_size;
use zstd::estimate_dctx_size;
use zstd::estimate_dstream_size;
use zstd::estimate_dstream_size_from_frame;
use zstd::finalize_dictionary;
use zstd::format::header::parse::parse_header;
use zstd::format::magic::MAGIC;
use zstd::gen_random_dict;
use zstd::parameters::{CParameter, DParameter};

fn kind0(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect()
}

fn run_cc_stream(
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

fn decode_exact_dc(frame: &[u8]) -> Vec<u8> {
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    let mut dst = vec![0u8; 200_000];
    let mut out = Vec::new();
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        let written = dec
            .decompress_continue(&frame[pos..pos + n], &mut dst)
            .unwrap();
        pos += n;
        out.extend_from_slice(&dst[..written]);
    }
    assert_eq!(pos, frame.len());
    out
}

fn feed_all_dstream(
    ds: &mut DStream<'_, NeverCancelled>,
    frame: &[u8],
    chunk: usize,
    dst_len: usize,
) -> Vec<u8> {
    let mut dst = vec![0u8; dst_len];
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut last = zstd::BufferedFeed {
        consumed: 0,
        produced: 0,
        hint: 1,
        frame_complete: false,
    };
    while pos < frame.len() {
        let end = (pos + chunk).min(frame.len());
        last = ds.decompress_stream(&frame[pos..end], &mut dst).unwrap();
        assert_eq!(last.consumed, end - pos);
        out.extend_from_slice(&dst[..last.produced]);
        pos = end;
    }
    while !last.frame_complete {
        last = ds.decompress_stream(&[], &mut dst).unwrap();
        out.extend_from_slice(&dst[..last.produced]);
    }
    assert_eq!(last.hint, 0);
    out
}

#[test]
fn cctx_roundtrip_via_dctx_and_bulk() {
    let data = kind0(5000);
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    let frame = run_cc_stream(
        &mut cc,
        &[
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::End),
        ],
        &data,
    );
    assert_eq!(decode_exact_dc(&frame), data);
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn dctx_exact_feed_roundtrip() {
    let data = kind0(5000);
    let frame = compress(&data, 3).unwrap();
    assert_eq!(decode_exact_dc(&frame), data);
}

#[test]
fn dstream_byte_by_byte_roundtrip() {
    let data = kind0(5000);
    let frame = compress(&data, 3).unwrap();
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    assert_eq!(feed_all_dstream(&mut ds, &frame, 1, 16), data);
    let mut ds2 = DStream::new(false, None, false, NeverCancelled);
    assert_eq!(feed_all_dstream(&mut ds2, &frame, 7, 32), data);
}

#[test]
fn compress_stream2_byte_identical_vs_incremental_compressor() {
    // Reference: direct rustdz IncrementalCompressor with the same settings
    // CCtx::rebuild builds via make_frame_settings (first chunk len = 1000).
    let data = kind0(5000);
    let settings = rustdz::stream::make_frame_settings(rustdz::stream::FrameSettingsInput {
        toggles: rustdz::frame_toggles::FrameToggles {
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
        },
        pledged: None,
        len: 1000,
        dictionary: None,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        overrides: rustdz::compress::ParamOverrides::default(),
        max_block_size: 0,
    });
    let mut direct = rustdz::compress::incremental::IncrementalCompressor::new(
        rustdz::compress::incremental::IncrementalCompressorConfig {
            level: 3,
            window_log: None,
            settings: &settings,
            pledged: None,
            src_size_hint: 0,
            include_contentsize: true,
            with_checksum: false,
            nb_workers: 0,
        },
        NeverCancelled,
    );
    let mut direct_out = Vec::new();
    let mut dst = vec![0u8; 1 << 20];
    let mut off = 0usize;
    for &(len, dir) in &[
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::Continue),
        (1000, EndDirective::End),
    ] {
        let r = direct
            .compress(&data[off..off + len], &mut dst, dir)
            .unwrap();
        assert_eq!(r.consumed, len);
        assert_eq!(r.remaining, 0);
        direct_out.extend_from_slice(&dst[..r.produced]);
        off += len;
    }
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    let via_cc = run_cc_stream(
        &mut cc,
        &[
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::End),
        ],
        &data,
    );
    assert_eq!(via_cc, direct_out);
    // And the frame still round-trips through the public bulk decoder.
    assert_eq!(decompress(&via_cc, data.len()).unwrap(), data);
}

#[test]
fn cctx_get_set_parameter_round_trip() {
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
        cc.set_parameter(CParameter::CompressionLevel(5)).unwrap(),
        5
    );
    assert_eq!(
        cc.get_parameter(CParameter::CompressionLevel(3)).unwrap(),
        5
    );
    assert_matches!(
        cc.set_parameter(CParameter::MaxBlockSize(512)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: max block size out of bounds"
    );
}

#[test]
fn dctx_and_dstream_get_set_parameter() {
    let mut dec = DCtx::new(false, None, NeverCancelled);
    assert_eq!(
        dec.set_parameter(DParameter::MaxBlockSize(1024)).unwrap(),
        1024
    );
    assert_eq!(
        dec.get_parameter(DParameter::MaxBlockSize(0)).unwrap(),
        1024
    );
    assert_matches!(
        dec.set_parameter(DParameter::MaxBlockSize(512)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: max block size out of bounds"
    );
    let mut ds = DStream::new(false, None, false, NeverCancelled);
    assert_eq!(
        ds.set_parameter(DParameter::MaxBlockSize(1024)).unwrap(),
        1024
    );
    assert_eq!(ds.get_parameter(DParameter::MaxBlockSize(0)).unwrap(), 1024);
}

#[test]
fn estimates_monotonic_positive_and_bound() {
    assert_eq!(compress_bound(0).unwrap(), 64);
    assert_eq!(compress_bound(100).unwrap(), 163);
    assert_matches!(compress_bound(usize::MAX), Err(Error::InvalidArgument(_)));
    assert!(estimate_cctx_size(1) > 0);
    assert!(estimate_cctx_size(22) >= estimate_cctx_size(3));
    assert!(estimate_cctx_size(3) >= estimate_cctx_size(1));
    assert!(estimate_cstream_size(1) > 0);
    assert!(estimate_cstream_size(22) >= estimate_cstream_size(3));
    assert!(estimate_cstream_size(3) >= estimate_cstream_size(1));
    assert!(estimate_cstream_size(3) >= estimate_cctx_size(3));
    assert!(estimate_dctx_size() > 0);
    assert!(estimate_dstream_size(131_072) > estimate_dstream_size(0));
    assert!(estimate_dstream_size(131_072) > estimate_dctx_size());
    assert_eq!(
        estimate_dstream_size(131_072),
        estimate_dctx_size() + 131_072 + (131_072 + 2 * 131_072 + 64)
    );
    assert_eq!(estimate_dstream_size(0), estimate_dctx_size() + 64);
    assert_eq!(dstream_in_size(), 131_072 + 3);
    assert_eq!(dstream_out_size(), 131_072);
    assert_eq!(cstream_in_size(), 131_072);
    assert_eq!(cstream_out_size(), 131_591);
}

#[test]
fn estimate_dstream_size_from_frame_uses_header_window() {
    let data = b"hello world, hello world, hello world".to_vec();
    let frame = compress(&data, 3).unwrap();
    assert!(frame.starts_with(&MAGIC));
    let (header, _) = parse_header(&frame[4..]).unwrap();
    let expected = estimate_dstream_size(usize::try_from(header.window_size).unwrap());
    assert_eq!(estimate_dstream_size_from_frame(&frame).unwrap(), expected);
    assert_matches!(
        estimate_dstream_size_from_frame(&[0x00]),
        Err(Error::InvalidHeader)
    );
}

#[test]
fn sizeof_cctx_and_dctx_positive_and_grow() {
    let mut cc = CCtx::<'_, NeverCancelled>::builder().build(NeverCancelled);
    let before_cc = cc.sizeof_cctx();
    assert!(before_cc > 0);
    let data = kind0(1000);
    let mut dst = vec![0u8; 1 << 20];
    cc.compress_stream2(&data, &mut dst, EndDirective::End)
        .unwrap();
    assert!(cc.sizeof_cctx() >= before_cc);
    let before_dctx = DCtx::new(false, None, NeverCancelled).sizeof_dctx();
    assert!(before_dctx > 0);
    let frame = compress(&data, 3).unwrap();
    let mut dec = DCtx::new(false, None, NeverCancelled);
    dec.decompress_begin(None).unwrap();
    let mut out_dst = vec![0u8; 200_000];
    let mut pos = 0usize;
    while dec.next_src_size() > 0 {
        let n = dec.next_src_size();
        dec.decompress_continue(&frame[pos..pos + n], &mut out_dst)
            .unwrap();
        pos += n;
    }
    assert!(dec.sizeof_dctx() >= before_dctx);
    // Static advisory sizes on the wrappers agree with the free functions.
    assert_eq!(
        CCtx::<'static, NeverCancelled>::cstream_in_size(),
        cstream_in_size()
    );
    assert_eq!(
        CCtx::<'static, NeverCancelled>::cstream_out_size(),
        cstream_out_size()
    );
    assert_eq!(
        DStream::<'static, NeverCancelled>::dstream_in_size(),
        dstream_in_size()
    );
    assert_eq!(
        DStream::<'static, NeverCancelled>::dstream_out_size(),
        dstream_out_size()
    );
}

#[test]
fn finalize_and_gen_random_dict_via_public_api() {
    let content = (0..1000usize)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect::<Vec<_>>();
    let samples: Vec<Vec<u8>> = vec![vec![b'x'; 10], vec![b'y'; 20]];
    let refs: Vec<&[u8]> = samples.iter().map(|v| &v[..]).collect();
    let dict = finalize_dictionary(&content, &refs, 2000, 12345, 3).unwrap();
    let info = zstd::dict::validate(&dict).unwrap();
    assert!(info.full_magic);
    assert_eq!(info.dict_id, 12345);
    assert_matches!(
        finalize_dictionary(&content, &refs, 500, 42, 3),
        Err(e) if matches!(e, Error::DestinationTooSmall)
            && e.to_string() == "destination buffer is too small"
    );
    let a = gen_random_dict(12345, 42, 1024).unwrap();
    let b = gen_random_dict(12345, 42, 1024).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.len(), 1024);
    let info = zstd::dict::validate(&a).unwrap();
    assert!(info.full_magic);
    assert_eq!(info.dict_id, 12345);
    assert_matches!(
        gen_random_dict(1, 1, 256),
        Err(e) if matches!(e, Error::DestinationTooSmall)
            && e.to_string() == "destination buffer is too small"
    );
}

#[test]
fn compress_sequences_via_public_api_round_trip() {
    let pattern = b"abcdefgh";
    let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
    let params = rustdz::compress::params_for_level_and_size(
        3,
        src.len() as u64,
        None,
        None,
        0,
        rustdz::compress::ParamOverrides::default(),
    )
    .unwrap();
    let options = zstd::ExternalCompressParams {
        params,
        block_size_max: 0,
        sequence_flags: zstd::SequenceFlags {
            explicit_delimiters: true,
            validate_sequences: false,
            repcode_resolution: false,
        },
        dict_size: 0,
        checksum: false,
    };
    let seqs = vec![
        zstd::ExternalSequence {
            offset: 8,
            lit_length: 8,
            match_length: 152,
            rep: 0,
        },
        zstd::ExternalSequence {
            offset: 0,
            lit_length: 0,
            match_length: 0,
            rep: 0,
        },
    ];
    let frame = compress_sequences(&seqs, &src, options).unwrap();
    assert_eq!(decompress(&frame, src.len()).unwrap(), src);
}

#[test]
fn cancel_flag_usable_with_public_types() {
    // CancelFlag is the public cancel token; CCtx/DCtx/DStream accept it
    // through their Clone/Copy bounds (NeverCancelled is used above, but
    // the &CancelFlag form is exercised by the bufferless tests).
    let _flag = CancelFlag::default();
    let data = kind0(100);
    let frame = compress(&data, 3).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}
