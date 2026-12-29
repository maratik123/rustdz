//! Free-function estimates, bound and dictionary tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;

use rustdz::Error;
use rustdz::compress::encode_frame;
use rustdz::format::header::parse::parse_header;
use rustdz::format::magic::MAGIC;
use zstd_c_compat::{
    compress_bound, estimate_cctx_size, estimate_cstream_size, estimate_dctx_size,
    estimate_dstream_size, estimate_dstream_size_from_frame, finalize_dictionary,
};

#[test]
fn compress_bound_matches_core() {
    assert_eq!(compress_bound(0).unwrap(), 64);
    assert_eq!(compress_bound(100).unwrap(), 163);
    assert_eq!(compress_bound(128 << 10).unwrap(), 131_072 + 512);
    assert_matches!(compress_bound(usize::MAX), Err(Error::InvalidArgument(_)));
}

#[test]
fn estimates_are_monotonic_and_positive() {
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
}

#[test]
fn estimate_dstream_size_formula() {
    // C: estimateDCtxSize() + min(window, BLOCKSIZE_MAX)
    //     + (window + 2*min(window, BLOCKSIZE_MAX) + 2*WILDCOPY_OVERLENGTH)
    let block = 131_072usize;
    assert_eq!(
        estimate_dstream_size(block),
        estimate_dctx_size() + block + (block + 2 * block + 64)
    );
    assert_eq!(
        estimate_dstream_size(100),
        estimate_dctx_size() + 100 + (100 + 2 * 100 + 64)
    );
    assert_eq!(estimate_dstream_size(0), estimate_dctx_size() + 64);
}

#[test]
fn estimate_dstream_size_from_frame_uses_header_window() {
    let data = b"hello world, hello world, hello world".to_vec();
    let frame = encode_frame(&data, false, 3).unwrap();
    assert!(frame.starts_with(&MAGIC));
    let (header, _) = parse_header(&frame[4..]).unwrap();
    let expected = estimate_dstream_size(usize::try_from(header.window_size).unwrap());
    assert_eq!(estimate_dstream_size_from_frame(&frame).unwrap(), expected);
    assert_matches!(
        estimate_dstream_size_from_frame(&[0x00]),
        Err(Error::InvalidHeader)
    );
    assert_matches!(
        estimate_dstream_size_from_frame(&[0x08, 0x00]),
        Err(Error::InvalidHeader)
    );
}

#[test]
fn finalize_dictionary_explicit_id() {
    let content = (0..1000usize)
        .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
        .collect::<Vec<_>>();
    let samples: Vec<Vec<u8>> = vec![vec![b'x'; 10], vec![b'y'; 20]];
    let refs: Vec<&[u8]> = samples.iter().map(|v| &v[..]).collect();
    let dict = finalize_dictionary(&content, &refs, 2000, 12345, 3).unwrap();
    let info = rustdz::dict::validate(&dict).unwrap();
    assert!(info.full_magic);
    assert_eq!(info.dict_id, 12345);
    assert_matches!(
        finalize_dictionary(&content, &refs, 500, 42, 3),
        Err(e) if matches!(e, Error::DestinationTooSmall)
            && e.to_string() == "destination buffer is too small"
    );
}
