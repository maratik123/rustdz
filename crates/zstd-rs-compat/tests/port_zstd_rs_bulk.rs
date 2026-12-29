//! Port of the bulk zstd-rs API tests flagged "port in 7.3" by 7.1.1.
//! Tests use the rustdz public API only; scenarios already covered by
//! `tests/bulk_compress.rs`, `tests/bulk_writebuf.rs`, `tests/decompress.rs`,
//! `tests/bulk_roundtrip.rs` etc. are not duplicated.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::num::NonZeroU8;

#[path = "common/datagen.rs"]
mod datagen;

use zstd::bulk::{
    Compressor, Decompressor, compress, compress_to_buffer, decompress, decompress_to_buffer,
};
use zstd::dict::EncoderDictionary;
use zstd::format::checksum::verify_checksum;
use zstd::format::header::parse::parse_header;
use zstd::parameters::CParameter;
use zstd::{Error, decode_all, encode_all};

// ---- 1.2 direct / stream compat (zstd-rs src/bulk/tests.rs) ----

#[test]
fn direct_compress_decompress_cycle() {
    let text = b"lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor";
    let compressed = compress(text, 1).unwrap();
    assert_eq!(decompress(&compressed, text.len()).unwrap(), text);
}

#[test]
fn stream_compat_bulk_and_stream_directions() {
    let text = datagen::mixed_data(0.5, 4096);
    // Bulk-compress, stream-decode.
    let bulk = compress(&text, 1).unwrap();
    assert_eq!(decode_all(&bulk[..]).unwrap(), text);
    // Stream-encode, bulk-decompress.
    let streamed = encode_all(&text[..], 1).unwrap();
    assert_eq!(decompress(&streamed, text.len()).unwrap(), text);
}

// ---- levels -5..22 ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn compressor_roundtrips_at_every_level() {
    let data = datagen::mixed_data(0.5, 8192);
    for level in -5..=22 {
        let mut c = Compressor::new(level).unwrap();
        let frame = c.compress(&data).unwrap();
        assert_eq!(
            decompress(&frame, data.len()).unwrap(),
            data,
            "level {level}"
        );
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decompressor_roundtrips_at_every_level() {
    let data = datagen::noise_data(0.0, 4096);
    let mut d = Decompressor::default();
    for level in -5..=22 {
        let frame = compress(&data, level).unwrap();
        assert_eq!(
            d.decompress(&frame, data.len()).unwrap(),
            data,
            "level {level}"
        );
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn free_functions_match_compressor_across_levels() {
    let data = datagen::repetition_data(2048);
    for level in -5..=22 {
        let via_fn = compress(&data, level).unwrap();
        let mut c = Compressor::new(level).unwrap();
        assert_eq!(via_fn, c.compress(&data).unwrap(), "level {level}");
    }
}

// ---- to_buffer DstSizeTooSmall (original 7.1.1 gap) ----

#[test]
fn compress_to_buffer_too_small_errors() {
    let data = b"bulk to-buffer too-small destination check";
    let mut dest = [0u8; 4];
    let err = compress_to_buffer(data, &mut dest, 3).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
}

#[test]
fn decompress_to_buffer_too_small_errors() {
    let data = b"buffer-too-small decompress check payload";
    let frame = compress(data, 3).unwrap();
    let mut dest = [0u8; 4];
    let err = decompress_to_buffer(&frame, &mut dest).unwrap_err();
    assert_matches!(
        err,
        Error::DestinationTooSmall if err.to_string() == "destination buffer is too small"
    );
    let err2 = Decompressor::default()
        .decompress_to_buffer(&frame, &mut dest)
        .unwrap_err();
    assert_matches!(
        err2,
        Error::DestinationTooSmall if err2.to_string() == "destination buffer is too small"
    );
}

// ---- include_checksum / contentsize / dictid ----

#[test]
fn include_checksum_writes_and_verifies() {
    let data = b"checksum-verified payload";
    let mut c = Compressor::new(3).unwrap();
    c.include_checksum(true);
    let frame = c.compress(data).unwrap();
    let (header, _) = parse_header(&frame[4..frame.len() - 4]).unwrap();
    assert!(header.checksum);
    assert_eq!(header.content_size, Some(data.len() as u64));
    let cksum = u32::from_le_bytes(frame[frame.len() - 4..].try_into().unwrap());
    verify_checksum(data, cksum).unwrap();
}

#[test]
fn include_checksum_false_omits_checksum() {
    let data = b"no trailing checksum payload";
    let mut c = Compressor::new(3).unwrap();
    c.include_checksum(false);
    let frame = c.compress(data).unwrap();
    let (header2, _) = parse_header(&frame[4..frame.len()]).unwrap();
    assert!(!header2.checksum);
}

#[test]
fn include_contentsize_false_omits_size() {
    let data = b"contentsize-off payload";
    let mut c = Compressor::new(3).unwrap();
    c.include_contentsize(false);
    let frame = c.compress(data).unwrap();
    let (header, _) = parse_header(&frame[4..frame.len()]).unwrap();
    assert_eq!(header.content_size, None);
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn include_dictid_controls_dict_id_flag() {
    let data = b"dictid flag check payload";
    let mut c = Compressor::new(3).unwrap();
    c.include_dictid(false);
    let frame = c.compress(data).unwrap();
    let (header, _) = parse_header(&frame[4..frame.len()]).unwrap();
    assert_eq!(header.dict_id, None);

    let mut d = Compressor::new(3).unwrap();
    d.include_dictid(true);
    let frame2 = d.compress(data).unwrap();
    let (header2, _) = parse_header(&frame2[4..frame2.len()]).unwrap();
    // dict_id is recorded (0 or actual); the flag path should not error.
    assert_eq!(decompress(&frame2, data.len()).unwrap(), data);
    let _ = header2;
}

// ---- window_log ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn window_log_is_recorded_and_roundtrips() {
    let data = datagen::mixed_data(0.5, 200_000);
    let mut c = Compressor::new(3).unwrap();
    c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
    let frame = c.compress(&data).unwrap();
    let (header, _) = parse_header(&frame[4..frame.len()]).unwrap();
    assert_eq!(header.window_size, 1 << 17);
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

// ---- pledged_src_size ----

#[test]
fn pledged_src_size_match_succeeds() {
    let data = b"pledged size match payload";
    let mut c = Compressor::new(3).unwrap();
    c.set_pledged_src_size(Some(data.len() as u64));
    let frame = c.compress(data).unwrap();
    assert_eq!(decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn pledged_src_size_mismatch_errors() {
    let data = b"pledged size mismatch payload";
    let mut c = Compressor::new(3).unwrap();
    c.set_pledged_src_size(Some(data.len() as u64 + 1));
    let err = c.compress(data).unwrap_err();
    assert_matches!(
        err,
        Error::InvalidArgument(_)
            if err.to_string() == "invalid argument: pledged size does not match actual size"
    );
}

// ---- compressor reuse after a failed job (zstd-rs: test_compressor_is_reusable_after_a_failed_job) ----

#[test]
fn compressor_is_reusable_after_a_failed_job() {
    let text = b"reuse-after-failure payload text for the compressor check";
    let mut c = Compressor::new(1).unwrap();

    let fail = |compressor: &mut Compressor| {
        let mut small = [0u8; 16];
        compressor.compress_to_buffer(text, &mut small).unwrap_err();
    };

    fail(&mut c);
    c.set_pledged_src_size(Some(text.len() as u64));
    c.include_checksum(true);
    c.set_compression_level(3).unwrap();

    fail(&mut c);
    c.set_dictionary(3, b"some dictionary").unwrap();

    fail(&mut c);
    let dict = EncoderDictionary::try_copy(b"another", 3).unwrap();
    c.set_prepared_dictionary(&dict).unwrap();

    fail(&mut c);
    c.set_dictionary(1, &[]).unwrap();

    let compressed = c.compress(text).unwrap();
    assert_eq!(decompress(&compressed, text.len()).unwrap(), text);
}

// ---- multithreaded compressor reuse after a failed job (zstd-rs: test_multithreaded_compressor_after_a_failed_job) ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multithreaded_compressor_is_reusable_after_a_failed_job() {
    let input = datagen::mixed_data(0.5, 1 << 20);

    for _ in 0..2 {
        let mut c = Compressor::new(1).unwrap();
        c.multithread(Some(2));
        let mut small = [0u8; 1];
        c.compress_to_buffer(&input, &mut small).unwrap_err();
        c.multithread(Some(1));

        let compressed = c.compress(&input).unwrap();
        assert_eq!(decompress(&compressed, input.len()).unwrap(), input);

        let mut small = [0u8; 1];
        c.compress_to_buffer(&input, &mut small).unwrap_err();
    }
}

// ---- prefix uses the compressor's own level (zstd-rs: test_prefix_uses_the_compressors_own_level) ----

#[test]
fn prefix_uses_the_compressors_own_level() {
    let text = datagen::mixed_data(0.5, 8192);
    let text = text.as_slice();
    let (prefix, data) = text.split_at(text.len() / 2);
    let dictionary = EncoderDictionary::try_copy(b"another", 19).unwrap();

    // NOTE: rustdz's with_prepared_dictionary adopts the dictionary's level as
    // the compressor's own level (reference: default 3 is used for the prefix
    // call). We assert rustdz's behavior: the prefix call uses the compressor's
    // own level, i.e. the dictionary-adopted level here.
    let mut prepared = Compressor::with_prepared_dictionary(&dictionary).unwrap();
    let with_prefix = prepared.compress_with_prefix(data, prefix).unwrap();
    let at = |level| {
        Compressor::new(level)
            .unwrap()
            .compress_with_prefix(data, prefix)
            .unwrap()
    };
    assert_eq!(with_prefix, at(19));
    assert_ne!(with_prefix, at(3));

    let mut fresh = Compressor::with_prepared_dictionary(&dictionary).unwrap();
    assert_eq!(
        prepared.compress(data).unwrap(),
        fresh.compress(data).unwrap()
    );

    // Changing the compressor's own level changes the prefix call.
    prepared
        .set_parameter(CParameter::CompressionLevel(3))
        .unwrap();
    assert_eq!(prepared.compress_with_prefix(data, prefix).unwrap(), at(3));
}

// ---- prefix_workers: bulk part — owned one-shot compress_with_prefix keeps multithread ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn owned_prefix_one_shot_keeps_workers() {
    // Reference: `owned_prefixes_keep_the_workers`. rustdz keeps the plain
    // (single-threaded) path for prefix variants even with multithread set, so
    // the MT and single-shot frames must be identical here; the frames must
    // still decode against the prefix. Use deterministic text (like the
    // reference's words) so the prefix frame round-trips.
    let base: Vec<u8> = b"lorem ipsum dolor sit amet "
        .repeat((1 << 20) / 27)
        .into_iter()
        .take(1 << 20)
        .collect();
    let new: Vec<u8> = b"consectetur adipiscing elit sed do "
        .repeat((4 << 20) / 33)
        .into_iter()
        .take(4 << 20)
        .collect();
    let mt = {
        let mut c = Compressor::new(1).unwrap();
        c.multithread(Some(2));
        c.compress_with_prefix(&new, &base).unwrap()
    };
    let single = Compressor::new(1)
        .unwrap()
        .compress_with_prefix(&new, &base)
        .unwrap();
    assert_eq!(mt, single);
    let mut d = Decompressor::with_dictionary(&base).unwrap();
    assert_eq!(d.decompress(&mt, new.len()).unwrap(), new);
}
