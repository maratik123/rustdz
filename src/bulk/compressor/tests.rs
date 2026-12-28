use super::Compressor;
use crate::bulk::Decompressor;
use crate::dict::EncoderDictionary;
use crate::error::Error;
use crate::format::header::parse::parse_header;
use crate::test_util::repeating_text_data;
use std::assert_matches;
use std::num::{NonZeroU8, NonZeroU32};

#[test]
fn raw_dict_frame_has_no_dict_id() {
    let mut c = Compressor::with_dictionary(3, b"raw prefix, no magic").unwrap();
    let data = b"hello world";
    let frame = c.compress(data).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn prepared_dict_frame_has_dict_id() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
    let data = b"hello world";
    let frame = c.compress(data).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
}

#[test]
fn with_dictionary_rejects_invalid_level_and_corrupt_header() {
    assert_matches!(
        Compressor::with_dictionary(23, b"dict"),
        Err(e) if matches!(e, Error::InvalidLevel(_)) && e.to_string() == "invalid compression level: 23"
    );
    assert_matches!(
        Compressor::with_dictionary(3, &0xEC30_A437u32.to_le_bytes()),
        Err(e) if matches!(e, Error::InvalidDictionary) && e.to_string() == "zstd could not load the dictionary"
    );
    // magic + dictID with no entropy tables is a corrupt header
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&0xEC30_A437u32.to_le_bytes());
    bytes.extend_from_slice(&0x42u32.to_le_bytes());
    assert_matches!(
        Compressor::with_dictionary(3, &bytes),
        Err(e) if matches!(e, Error::InvalidDictionary) && e.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn window_log_validates_range() {
    let max = if cfg!(target_pointer_width = "64") {
        31u8
    } else {
        30u8
    };
    let mut c = Compressor::new(3).unwrap();
    assert_matches!(
        c.window_log(Some(NonZeroU8::new(9).unwrap())),
        Err(e) if matches!(e, Error::InvalidArgument(_)) && e.to_string() == "invalid argument: invalid window log"
    );
    assert_matches!(
        c.window_log(Some(NonZeroU8::new(max + 1).unwrap())),
        Err(e) if matches!(e, Error::InvalidArgument(_)) && e.to_string() == "invalid argument: invalid window log"
    );
    assert_matches!(c.window_log(Some(NonZeroU8::new(10).unwrap())), Ok(()));
    assert_matches!(c.window_log(Some(NonZeroU8::new(max).unwrap())), Ok(()));
}

#[test]
fn window_log_feeds_compress() {
    let mut c = Compressor::new(3).unwrap();
    c.window_log(Some(NonZeroU8::new(14).unwrap())).unwrap();
    let a = c.compress(&vec![0x42u8; 40_000]).unwrap();
    let mut c2 = Compressor::new(3).unwrap(); // default (no override)
    let b = c2.compress(&vec![0x42u8; 40_000]).unwrap();
    assert_ne!(a, b);
}

#[test]
fn set_compression_level_clears_dictionary() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
    c.set_compression_level(5).unwrap();
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn set_parameter_checksum_flag_roundtrip() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::ChecksumFlag(true))
        .unwrap();
    let frame = c.compress(b"hello world").unwrap();
    assert!(frame.len() > 4 + 4); // magic + header + content + 4-byte checksum
    let mut c2 = Compressor::new(3).unwrap();
    c2.set_parameter(crate::parameters::CParameter::ChecksumFlag(false))
        .unwrap();
    let frame2 = c2.compress(b"hello world").unwrap();
    let r = &frame2[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(!header.checksum);
}

#[test]
fn set_parameter_content_size_flag_roundtrip() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::ContentSizeFlag(false))
        .unwrap();
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.content_size.is_none());
}

#[test]
fn set_parameter_format_magicless_omits_magic() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::Format(
        crate::parameters::FrameFormat::Magicless,
    ))
    .unwrap();
    let frame = c.compress(b"hello world").unwrap();
    let (header, _) = parse_header(&frame[..]).unwrap();
    assert_eq!(header.content_size, Some(11));
}

#[test]
fn set_parameter_compression_level_and_window_log_ok() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::CompressionLevel(5))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(12))
        .unwrap();
    let frame = c.compress(b"hello world").unwrap();
    assert!(frame.len() > 4);
}

#[test]
fn set_parameter_window_log_zero_is_default() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(12))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(0))
        .unwrap();
    let frame = c.compress(b"hello world").unwrap();
    let mut c_default = Compressor::new(3).unwrap();
    assert_eq!(frame, c_default.compress(b"hello world").unwrap());
}

#[test]
fn set_parameter_window_log_low_values_accepted() {
    let max = if cfg!(target_pointer_width = "64") {
        31u32
    } else {
        30u32
    };
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(1))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(9))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::WindowLog(max))
        .unwrap();
    let err = c
        .set_parameter(crate::parameters::CParameter::WindowLog(max + 1))
        .unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: invalid window log");
}

#[test]
fn set_parameter_job_size_and_overlap_log_ok() {
    let mut c = Compressor::new(3).unwrap();
    // JobSize/OverlapSizeLog are MT-only but silently accepted.
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::JobSize(0)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::JobSize(1)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::JobSize(1_000_000_000)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(0)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(1)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(9)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(100)),
        Ok(())
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
            true
        )),
        Ok(())
    );
}

#[test]
fn job_size_and_overlap_log_ignored_in_single_thread_path() {
    let data = repeating_text_data(300 * 1024);
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::JobSize(1024 * 1024))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::OverlapSizeLog(4))
        .unwrap();
    let frame = c.compress(&data).unwrap();
    let mut c_default = Compressor::new(3).unwrap();
    let default_frame = c_default.compress(&data).unwrap();
    assert_eq!(frame, default_frame);
}

#[test]
fn set_pledged_src_size_mismatch_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_pledged_src_size(Some(42));
    let frame = c.compress(b"hello world");
    assert_matches!(
        frame,
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    c.set_pledged_src_size(Some(11));
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.content_size, Some(11));
    c.set_pledged_src_size(None);
    let _ = c.compress(b"hello world").unwrap();
}

#[test]
fn include_checksum_applied() {
    let mut c = Compressor::new(3).unwrap();
    c.include_checksum(true);
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.checksum);
}

#[test]
fn include_contentsize_applied() {
    let mut c = Compressor::new(3).unwrap();
    c.include_contentsize(false);
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.content_size.is_none());
}

#[test]
fn include_magicbytes_applied() {
    let mut c = Compressor::new(3).unwrap();
    c.include_magicbytes(false);
    let frame = c.compress(b"hello world").unwrap();
    let (header, _) = parse_header(&frame[..]).unwrap();
    assert_eq!(header.content_size, Some(11));
    let mut c2 = Compressor::new(3).unwrap();
    c2.include_magicbytes(true);
    let frame2 = c2.compress(b"hello world").unwrap();
    assert_eq!(&frame2[..4], &[0x28, 0xB5, 0x2F, 0xFD][..]);
}

#[test]
fn include_dictid_applied() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
    c.include_dictid(false);
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
    c.include_dictid(true);
    let frame2 = c.compress(b"hello world").unwrap();
    let r2 = &frame2[4..];
    let (header2, _) = parse_header(r2).unwrap();
    assert_eq!(header2.dict_id, NonZeroU32::new(0x1234_5678));
}

#[test]
fn long_distance_matching_ok_and_roundtrips() {
    // Level 15 uses BtUltra2 strategy with a default window log of 22
    // (LDM off by default); forcing LDM on must still emit a valid frame.
    let mut c = Compressor::new(15).unwrap();
    c.long_distance_matching(true);
    let mut data = Vec::new();
    for i in 0..4096usize / 64 {
        data.extend_from_slice(
            format!("line {i:06}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
    }
    data.truncate(4096);
    let frame = c.compress(&data).unwrap();
    assert!(frame.len() > 4);
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
    let mut c2 = Compressor::new(15).unwrap();
    c2.long_distance_matching(false);
    let frame2 = c2.compress(&data).unwrap();
    assert!(frame2.len() > 4);
    let out = crate::test_util::decompress_golden(&frame2, None);
    assert_eq!(out, data);
}

#[test]
fn set_parameter_enable_long_distance_matching_ok() {
    let mut c = Compressor::new(15).unwrap();
    c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
        true,
    ))
    .unwrap();
    let frame = c.compress(&vec![0xAB; 1024usize]).unwrap();
    assert!(frame.len() > 4);
}

#[test]
fn set_target_cblock_size_roundtrip_single_block() {
    // Target cblock size budgets sub-blocks inside an outer block, not the
    // outer block layout: 150_000 bytes at level 3 still emits the plain
    // outer blocks (target only drives in-block sub-block slicing).
    let mut c = Compressor::new(3).unwrap();
    c.set_target_cblock_size(NonZeroU32::new(1024));
    let mut data = Vec::new();
    for i in 0..150_000u32 {
        data.push(u8::try_from(i % 251).unwrap());
    }
    let frame = c.compress(&data).unwrap();
    let r = &frame[4..];
    let (header, mut rest) = parse_header(r).unwrap();
    assert!(header.single_segment);
    loop {
        let (block, next) =
            crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
        let body = match block.kind {
            crate::decompress::block::BlockKind::Rle => 1,
            _ => block.size as usize,
        };
        rest = &next[body..];
        if block.last_block {
            break;
        }
    }
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn set_target_cblock_size_none_unchanged() {
    let mut c = Compressor::new(3).unwrap();
    c.set_target_cblock_size(None);
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let frame = c.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn set_parameter_target_cblock_size_ok() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::TargetCBlockSize(1024))
        .unwrap();
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let frame = c.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);

    // Zero maps to no constraint and is accepted.
    let mut c2 = Compressor::new(3).unwrap();
    c2.set_parameter(crate::parameters::CParameter::TargetCBlockSize(0))
        .unwrap();
    let frame2 = c2.compress(&data).unwrap();
    assert!(frame2.len() > 4);
}

#[test]
fn set_parameter_strategy_btultra_roundtrips() {
    let data: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from(i % 43).unwrap())
        .collect();
    let mut c = Compressor::new(7).unwrap(); // default strategy: Lazy2
    c.set_parameter(crate::parameters::CParameter::Strategy(
        crate::parameters::Strategy::BtUltra,
    ))
    .unwrap();
    let frame = c.compress(&data).unwrap();
    // Valid frame; strategy was applied (does not error).
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn set_parameter_strategy_greedy_roundtrips() {
    let data: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from(i % 43).unwrap())
        .collect();
    let mut c = Compressor::new(7).unwrap();
    c.set_parameter(crate::parameters::CParameter::Strategy(
        crate::parameters::Strategy::Greedy,
    ))
    .unwrap();
    let frame = c.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn second_compress_on_same_compressor_advances_row_hash_salt() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 65536 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(65536);
    let mut c = Compressor::new(5).unwrap();
    let first = c.compress(&data).unwrap();
    assert_eq!(c.workspace.row_hash_salt, FIRST_HASH_SALT);
    assert_ne!(c.workspace.row_hash_salt_entropy, 0);
    let entropy_after_first = c.workspace.row_hash_salt_entropy;
    let second = c.compress(&data).unwrap();
    assert_eq!(crate::test_util::decompress_golden(&first, None), data);
    assert_eq!(crate::test_util::decompress_golden(&second, None), data);
    assert_eq!(
        c.workspace.row_hash_salt,
        advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
    );
    assert_ne!(c.workspace.row_hash_salt_entropy, entropy_after_first);
}

#[test]
fn second_mt_compress_on_same_compressor_advances_pool_hash_salt() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 600_000 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(600_000);
    let mut c = Compressor::new(5).unwrap();
    c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
    c.set_parameter(crate::parameters::CParameter::Strategy(
        crate::parameters::Strategy::Greedy,
    ))
    .unwrap();
    c.multithread(Some(1));
    let first = c.compress(&data).unwrap();
    let pool_after_first = c.mt_salt_pool.states();
    assert_ne!(pool_after_first, []);
    for (salt, entropy) in &pool_after_first {
        assert_eq!(*salt, FIRST_HASH_SALT);
        assert_ne!(*entropy, 0);
    }
    let second = c.compress(&data).unwrap();
    assert_eq!(crate::test_util::decompress_golden(&first, None), data);
    assert_eq!(crate::test_util::decompress_golden(&second, None), data);
    let pool_after_second = c.mt_salt_pool.states();
    assert_eq!(pool_after_second.len(), pool_after_first.len());
    for ((salt, entropy), (first_salt, first_entropy)) in
        pool_after_second.iter().zip(&pool_after_first)
    {
        assert_eq!(*first_salt, FIRST_HASH_SALT);
        assert_eq!(*salt, advance_hash_salt(FIRST_HASH_SALT, *first_entropy));
        assert_ne!(*entropy, *first_entropy);
    }
}

#[test]
fn second_mt_compress_small_on_same_compressor_advances_workspace_row_hash_salt() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 65536 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(65536);
    let configure = |c: &mut Compressor| {
        c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::Greedy,
        ))
        .unwrap();
        c.multithread(Some(1));
    };
    let mut c = Compressor::new(5).unwrap();
    configure(&mut c);
    let first = c.compress(&data).unwrap();
    assert_eq!(c.workspace.row_hash_salt, FIRST_HASH_SALT);
    assert_ne!(c.workspace.row_hash_salt_entropy, 0);
    let entropy_after_first = c.workspace.row_hash_salt_entropy;
    let second = c.compress(&data).unwrap();
    assert_eq!(crate::test_util::decompress_golden(&first, None), data);
    assert_eq!(crate::test_util::decompress_golden(&second, None), data);
    assert_eq!(
        c.workspace.row_hash_salt,
        advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
    );
    assert_ne!(c.workspace.row_hash_salt_entropy, entropy_after_first);
    // A fresh Compressor starts from the zeroed CCtx, so its first frame
    // is byte-identical to `first`; the salt progression above (not a
    // byte difference, which this input's matches do not expose) pins
    // that `second` was encoded from the advanced salt state.
    let mut fresh = Compressor::new(5).unwrap();
    configure(&mut fresh);
    let fresh_first = fresh.compress(&data).unwrap();
    assert_eq!(first, fresh_first);
}

#[cfg(feature = "parallel")]
#[test]
fn second_mt_compress_parallel_advances_pool_hash_salt() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 600_000 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(600_000);
    let mut c = Compressor::new(5).unwrap();
    c.window_log(Some(NonZeroU8::new(17).unwrap())).unwrap();
    c.set_parameter(crate::parameters::CParameter::Strategy(
        crate::parameters::Strategy::Greedy,
    ))
    .unwrap();
    c.multithread(Some(2));
    let first = c.compress(&data).unwrap();
    let pool_after_first = c.mt_salt_pool.states();
    assert_ne!(pool_after_first, []);
    for (salt, entropy) in &pool_after_first {
        assert_eq!(*salt, FIRST_HASH_SALT);
        assert_ne!(*entropy, 0);
    }
    let second = c.compress(&data).unwrap();
    assert_eq!(crate::test_util::decompress_golden(&first, None), data);
    assert_eq!(crate::test_util::decompress_golden(&second, None), data);
    let pool_after_second = c.mt_salt_pool.states();
    assert_eq!(pool_after_second.len(), pool_after_first.len());
    for ((salt, entropy), (first_salt, first_entropy)) in
        pool_after_second.iter().zip(&pool_after_first)
    {
        assert_eq!(*first_salt, FIRST_HASH_SALT);
        assert_eq!(*salt, advance_hash_salt(FIRST_HASH_SALT, *first_entropy));
        assert_ne!(*entropy, *first_entropy);
    }
}

#[test]
fn set_parameter_strategy_unsupported_none() {
    // Strategy is applied for every variant; the core dispatches all 9.
    let data: Vec<u8> = (0..2048usize)
        .map(|i| u8::try_from(i % 43).unwrap())
        .collect();
    for strategy in [
        crate::parameters::Strategy::Fast,
        crate::parameters::Strategy::DFast,
        crate::parameters::Strategy::Greedy,
        crate::parameters::Strategy::Lazy,
        crate::parameters::Strategy::Lazy2,
        crate::parameters::Strategy::BtLazy2,
        crate::parameters::Strategy::BtOpt,
        crate::parameters::Strategy::BtUltra,
        crate::parameters::Strategy::BtUltra2,
    ] {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(strategy))
            .unwrap();
        let frame = c.compress(&data).unwrap();
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }
}

#[test]
fn multithread_sets_workers_and_encodes() {
    let data = b"multithread routing smoke data".to_vec();
    let mut c = Compressor::new(3).unwrap();
    c.multithread(Some(1));
    let frame = c.compress(&data).unwrap();
    let (header, _) = parse_header(&frame[4..]).unwrap();
    assert_eq!(header.content_size, Some(data.len() as u64));
}

#[test]
fn multithread_tier3_roundtrips() {
    let data = b"tier3 roundtrip fixture segment".repeat(3000);
    let mut m = Compressor::new(3).unwrap();
    m.multithread(Some(0));
    let frame = m.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn multithread_tier1_roundtrips() {
    let data = b"hello world, this is a multithread roundtrip fixture data".repeat(200);
    let mut m = Compressor::new(3).unwrap();
    m.multithread(Some(1));
    let frame = m.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn compress_with_prefix_uses_prefix_as_dictionary() {
    let mut c = Compressor::new(3).unwrap();
    let data = b"some data sharing content with the prefix";
    let prefix = b"prefix shared content";
    let frame = c.compress_with_prefix(data, prefix).unwrap();
    // Frame produced; raw prefix carries no dict id (raw-dictionary framing).
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn compress_to_buffer_with_prefix_matches_compress_with_prefix() {
    let mut c = Compressor::new(3).unwrap();
    let data = b"some data sharing content with the prefix";
    let prefix = b"prefix shared content";
    let mut buf = vec![0u8; 4096];
    let n = c
        .compress_to_buffer_with_prefix(data, &mut buf, prefix)
        .unwrap();
    let frame = &buf[..n];
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn compress_with_prefix_restores_dictionary_state() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
    c.compress_with_prefix(b"hello world", b"prefix").unwrap();
    // prepared dictionary is restored after the call
    let frame = c.compress(b"hello world").unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
}

#[test]
fn set_parameter_hash_log_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::HashLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::HashLog(6))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::HashLog(30))
        .unwrap();
    let err = c
        .set_parameter(crate::parameters::CParameter::HashLog(5))
        .unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: param out of bounds");
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::HashLog(31)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_ldm_hash_log_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmHashLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmHashLog(6))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmHashLog(30))
        .unwrap();
    let err = c
        .set_parameter(crate::parameters::CParameter::LdmHashLog(5))
        .unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: param out of bounds");
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::LdmHashLog(31)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_ldm_min_match_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmMinMatch(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4096))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(3)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(4097)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_ldm_bucket_size_log_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(1))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(8))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(9)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_ldm_hash_rate_log_bounds_ok_and_errors() {
    let max = if cfg!(target_pointer_width = "64") {
        25
    } else {
        24
    };
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(max))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_ldm_compress_deterministic() {
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 97) as u8).collect();
    let mut frames = Vec::new();
    for _ in 0..2 {
        let mut c = Compressor::new(3).unwrap();
        c.set_parameter(crate::parameters::CParameter::Strategy(
            crate::parameters::Strategy::BtUltra,
        ))
        .unwrap();
        c.set_parameter(crate::parameters::CParameter::EnableLongDistanceMatching(
            true,
        ))
        .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashLog(0))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmMinMatch(32))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmBucketSizeLog(4))
            .unwrap();
        c.set_parameter(crate::parameters::CParameter::LdmHashRateLog(8))
            .unwrap();
        frames.push(c.compress(&data).unwrap());
    }
    assert_eq!(frames[0], frames[1]);
    let decoded = crate::bulk::decompress(&frames[0], data.len()).unwrap();
    assert_eq!(decoded, data);
}

#[test]
fn set_parameter_chain_log_bounds_ok_and_errors() {
    let max = if cfg!(target_pointer_width = "64") {
        30
    } else {
        29
    };
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::ChainLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::ChainLog(6))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::ChainLog(max))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::ChainLog(5)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::ChainLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_search_log_bounds_ok_and_errors() {
    let max = if cfg!(target_pointer_width = "64") {
        30
    } else {
        29
    };
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::SearchLog(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::SearchLog(1))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::SearchLog(max))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::SearchLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_min_match_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::MinMatch(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::MinMatch(3))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::MinMatch(7))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::MinMatch(2)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::MinMatch(8)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_target_length_bounds_ok_and_errors() {
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::TargetLength(0))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::TargetLength(131_072))
        .unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::TargetLength(131_073)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn set_parameter_cparams_roundtrips() {
    let data: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from(i % 43).unwrap())
        .collect();
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(crate::parameters::CParameter::HashLog(20))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::ChainLog(18))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::SearchLog(5))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::MinMatch(5))
        .unwrap();
    c.set_parameter(crate::parameters::CParameter::TargetLength(16))
        .unwrap();
    let frame = c.compress(&data).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn compress_into_vec_roundtrips_single_and_multi_block() {
    let data_64k = repeating_text_data(64 * 1024);
    let data_300k = repeating_text_data(300 * 1024);
    let mut c = Compressor::new(3).unwrap();
    let mut dst = Vec::new();
    let n = c.compress_into_vec(&data_64k, &mut dst).unwrap();
    assert!(n > 0);
    assert_eq!(dst.len(), n);
    let mut d = Decompressor::default();
    let mut out = Vec::new();
    d.decompress_into_vec(&dst, &mut out).unwrap();
    assert_eq!(out, data_64k);

    let n = c.compress_into_vec(&data_300k, &mut dst).unwrap();
    assert!(n > 0);
    let mut out2 = Vec::new();
    d.decompress_into_vec(&dst, &mut out2).unwrap();
    assert_eq!(out2, data_300k);
}

#[test]
fn compress_into_vec_retains_dst_capacity_across_calls() {
    let data = repeating_text_data(64 * 1024);
    let mut c = Compressor::new(3).unwrap();
    let mut dst = Vec::new();
    c.compress_into_vec(&data, &mut dst).unwrap();
    let cap = dst.capacity();
    assert!(cap > 0);
    c.compress_into_vec(&data, &mut dst).unwrap();
    assert!(dst.capacity() >= cap);
}

#[test]
fn compress_to_slice_exact_fit_and_undersized() {
    let data = repeating_text_data(64 * 1024);
    let mut c = Compressor::new(3).unwrap();
    // First exact-fit call to learn the required size.
    let mut scratch = Vec::new();
    c.compress_into_vec(&data, &mut scratch).unwrap();
    let n = scratch.len();

    let mut dst = vec![0u8; n];
    let written = c.compress_to_slice(&data, &mut dst).unwrap();
    assert_eq!(written, n);
    assert_eq!(dst, scratch);

    let mut small = vec![0u8; n - 1];
    let err = c.compress_to_slice(&data, &mut small).unwrap_err();
    assert_eq!(err.to_string(), "destination buffer is too small");

    let mut tiny = [0u8; 1];
    let err = c.compress_to_slice(&data, &mut tiny).unwrap_err();
    assert_eq!(err.to_string(), "destination buffer is too small");
}

#[test]
fn compress_to_slice_with_checksum() {
    let data = repeating_text_data(1024);
    let mut c = Compressor::new(3).unwrap();
    c.include_checksum(true);
    let mut scratch = Vec::new();
    c.compress_into_vec(&data, &mut scratch).unwrap();
    let mut dst = vec![0u8; scratch.len()];
    let written = c.compress_to_slice(&data, &mut dst).unwrap();
    assert_eq!(written, scratch.len());
    assert_eq!(dst, scratch);
}

#[test]
fn set_parameter_max_block_size_caps_blocks() {
    use crate::decompress::block::parse_block_header;
    use crate::format::header::parse::parse_header;
    let data = repeating_text_data(5_000);
    let mut c = Compressor::new(3).unwrap();
    assert_matches!(
        c.set_parameter(crate::parameters::CParameter::MaxBlockSize(512)),
        Err(Error::InvalidArgument(_))
    );
    c.set_parameter(crate::parameters::CParameter::MaxBlockSize(1024))
        .unwrap();
    let frame = c.compress(&data).unwrap();
    let (_, rest) = parse_header(&frame[4..]).unwrap();
    let mut sizes = Vec::new();
    let mut r = rest;
    loop {
        let (block, rest2) = parse_block_header(r, 1 << 20).unwrap();
        sizes.push(block.size);
        let consumed = match block.kind {
            crate::decompress::block::BlockKind::Raw
            | crate::decompress::block::BlockKind::Compressed => block.size as usize,
            crate::decompress::block::BlockKind::Rle => 1,
        };
        r = &rest2[consumed..];
        if block.last_block {
            break;
        }
    }
    assert!(sizes.len() > 1);
    assert!(sizes.iter().all(|&size| size <= 1024));
    let mut d = Decompressor::default();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn compress_into_vec_same_buffer_reused_across_data_sizes() {
    let mut c = Compressor::new(3).unwrap();
    let mut dst = Vec::new();
    let small = b"tiny".to_vec();
    let big = repeating_text_data(300 * 1024);
    c.compress_into_vec(&small, &mut dst).unwrap();
    let small_n = dst.len();
    c.compress_into_vec(&big, &mut dst).unwrap();
    assert!(dst.len() > small_n);
    let mut out = Vec::new();
    Decompressor::default()
        .decompress_into_vec(&dst, &mut out)
        .unwrap();
    assert_eq!(out, big);
}
