use super::*;
use crate::cancel::NeverCancelled;
use crate::compress::block::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::params::{adjust_cparams, clamp_params, params_for_level_and_size};
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;
use std::borrow::Cow;
use std::num::NonZeroU8;
use std::num::NonZeroU32;

use crate::cancel::CancelFlag;
use crate::compress::params::ParamOverrides;
use crate::decompress::frame::{DecompressInput, decompress_frame_with_dict};
use crate::dict::EncoderDictionary;
use crate::format::header::parse::parse_header;
use crate::test_util::{no_dict_settings, prepared_dict_settings, raw_dict_settings};
use crate::workspace::DecompressWorkspace;
use std::assert_matches;

#[test]
fn magicless_frame_omits_magic_bytes_and_parses_as_header() {
    let data = b"hello world";
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: false,
        content_size: Some(data.len() as u64),
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    assert!(
        !frame.starts_with(&MAGIC),
        "magicless frame must not start with the 4-byte magic"
    );
    // Header parses from offset 0 (no magic skip).
    let (header, rest) = parse_header(&frame).unwrap();
    assert!(header.single_segment);
    assert_eq!(header.content_size, Some(data.len() as u64));
    assert!(!header.checksum);
    assert_ne!(rest, []);
    // A magic-bearing frame for the same data differs by exactly the 4-byte magic.
    let magic_settings = FrameSettings {
        magicbytes: true,
        ..settings.clone()
    };
    let magic_frame =
        encode_frame_with_settings(data, false, 3, None, &magic_settings, NeverCancelled).unwrap();
    assert_eq!(frame.len() + MAGIC.len(), magic_frame.len());
    assert!(magic_frame.starts_with(&MAGIC));
    // Round-trip is not supported here: the decompress core requires magic
    // bytes (parsing magicless frames is a separate task).
}

#[test]
fn single_segment_empty_frame_roundtrip() {
    let frame = encode_frame(&[], false, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, []);
}

#[test]
fn reused_workspace_advances_row_hash_salt_on_second_frame() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let data = crate::compress::parity_fixtures::fill_deterministic(65536);
    let mut settings = no_dict_settings(&data);
    settings.strategy = Some(Strategy::Greedy);
    let mut workspace = CompressWorkspace::new();
    let mut blocks = Vec::new();
    let mut out = Vec::new();
    let make_input = || FrameCoreInput {
        data: &data,
        with_checksum: false,
        level: 5,
        window_log: Some(NonZeroU8::new(17).unwrap()),
        settings: &settings,
        dict_size: 0,
        cancel: NeverCancelled,
        sub_chunk_size: None,
        job_last: true,
        job_first: true,
    };
    encode_frame_into_out(make_input(), &mut workspace, &mut blocks, &mut out).unwrap();
    assert_eq!(workspace.row_hash_salt, FIRST_HASH_SALT);
    assert_ne!(workspace.row_hash_salt_entropy, 0);
    let entropy_after_first = workspace.row_hash_salt_entropy;
    let first_frame = out.clone();
    encode_frame_into_out(make_input(), &mut workspace, &mut blocks, &mut out).unwrap();
    assert_eq!(
        workspace.row_hash_salt,
        advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
    );
    assert_ne!(workspace.row_hash_salt_entropy, entropy_after_first);
    assert_eq!(
        crate::test_util::decompress_golden(&first_frame, None),
        data
    );
    assert_eq!(crate::test_util::decompress_golden(&out, None), data);
}

#[test]
fn single_segment_small_frame_roundtrips_and_is_checksummed() {
    let data = b"hello world";
    let frame = encode_frame(data, true, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn single_segment_empty_frame_with_checksum() {
    let frame = encode_frame(&[], true, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, []);
}

#[test]
fn prepared_full_dict_frame_emits_dict_id_and_roundtrips() {
    use crate::decompress::frame::{DecompressInput, decompress_frame_with_dict};
    use crate::dict::{DictState, EncoderDictionary};
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(11),
        dictionary: Some(DictState::Prepared(&dict)),
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let data = b"hello world";
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
    let out =
        crate::test_util::decompress_golden(&frame, Some(NonZeroU32::new(0x1234_5678).unwrap()));
    assert_eq!(out, data);

    let mut out2 = Vec::new();
    assert_matches!(
        decompress_frame_with_dict(
            DecompressInput {
                data: &frame,
                out: &mut out2,
                expected_dict_id: NonZeroU32::new(0x0000_0001),
                dict: None,
                max_window_size: None,
                magicbytes: None,
                max_block_size: 0,
                cancel: NeverCancelled,
            },
            &mut DecompressWorkspace::new(),
        ),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );

    let mut out3 = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: &frame,
            out: &mut out3,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )
    .unwrap();
    assert_eq!(out3, data);

    settings.dictionary = Some(DictState::Raw(Cow::Borrowed(b"raw")));
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn raw_dict_prefix_used_in_match_finding() {
    // The data shares a long run with the raw-dictionary prefix, so the
    // compressor should emit matches into the dictionary window. Decompress
    // side is pending (4.2.8b); here we only verify the compress-side output.
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let settings = raw_dict_settings(dict, data);
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());
    // The data is identical to the dictionary prefix, so the frame should be
    // much smaller than the raw block encoding (3-byte header + data).
    let no_dict = encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &no_dict_settings(data),
        NeverCancelled,
    )
    .unwrap();
    assert!(frame.len() < no_dict.len());
}

#[test]
fn prepared_dict_uses_prefix_in_match_finding() {
    let bytes = crate::dict::valid_full_dict(
        0x7777_7777,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_new(&bytes, 3).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let settings = prepared_dict_settings(&dict, data);
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0x7777_7777));
    // Compress-side only (4.2.8b decompress core pending): the frame parses
    // and is smaller than a no-dictionary frame (dict content matched).
    let no_dict = encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &no_dict_settings(data),
        NeverCancelled,
    )
    .unwrap();
    assert!(frame.len() < no_dict.len());
}

#[test]
fn rle_only_frame_roundtrip() {
    let data = vec![0xAA; 300];
    let frame = encode_frame(&data, false, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn compressed_data_roundtrip() {
    let mut data = Vec::new();
    for i in 0..100u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    let data = data.repeat(10);
    let frame = encode_frame(&data, false, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn multi_block_frame_roundtrip() {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    let frame = encode_frame(&data, false, 3).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

fn multi_block_data() -> Vec<u8> {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    data
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn cancelled_flag_aborts_frame_encoding() {
    let data = multi_block_data();
    let flag = CancelFlag::default();
    flag.cancel();
    let settings = no_dict_settings(&data);
    let result = encode_frame_with_settings(&data, false, 3, None, &settings, flag);
    assert_matches!(
        result,
        Err(e) if matches!(e, Error::Cancelled) && e.to_string() == "operation cancelled"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn never_flag_encodes_multi_block_frame_normally() {
    let data = multi_block_data();
    let settings = no_dict_settings(&data);
    let frame =
        encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn target_cblock_size_single_outer_block() {
    // The target cblock size budgets sub-blocks inside an outer block; the
    // outer layout is unchanged (a 100 KB block at level 3 still emits a
    // single outer block). Sub-block splitting is only visible inside the
    // compressed body, so this asserts the round-trip plus the outer shape.
    let mut data = vec![0u8; 100_000];
    for (i, b) in data.iter_mut().enumerate() {
        *b = u8::try_from(i % 251).unwrap();
    }
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(data.len() as u64),
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: NonZeroU32::new(1024),
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame =
        encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, mut rest) = parse_header(r).unwrap();
    assert!(header.single_segment);
    let mut blocks = 0usize;
    loop {
        let (block, next) =
            crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
        blocks += 1;
        let body = match block.kind {
            crate::decompress::block::BlockKind::Rle => 1,
            _ => block.size as usize,
        };
        rest = &next[body..];
        if block.last_block {
            break;
        }
    }
    assert_eq!(
        blocks, 1,
        "target_cblock_size must not change the outer layout"
    );
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn last_block_flag_set_on_final_block() {
    let data = vec![0xAA; 100];
    let frame = encode_frame(&data, false, 3).unwrap();
    let r = &frame[4..];
    let (header, rest) = parse_header(r).unwrap();
    assert!(header.single_segment);
    let (block, _) =
        crate::decompress::block::parse_block_header(rest, header.window_size).unwrap();
    assert!(block.last_block);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encode_frame_with_custom_block_size_max_roundtrips() {
    let data = vec![0xAB; 200_000usize];
    let settings = FrameSettings {
        magicbytes: true,
        content_size: Some(200_000),
        dictionary: None,
        block_size_max: 65_536,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame =
        encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
    let out = crate::test_util::decompress_golden(&frame, None);
    assert_eq!(out, data);
}

#[test]
fn single_segment_requires_content_size_flag() {
    // C reference: singleSegment = contentSizeFlag && windowSize >= pledgedSrcSize.
    // windowLog 10 (1024) >= data (100 bytes), but no content-size flag: not single-segment.
    let data = vec![0xAA; 100];
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        content_size: None,
        magicbytes: true,
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::MIN),
        &settings,
        NeverCancelled,
    )
    .unwrap();
    let parsed = parse_header(&frame[4..]).unwrap().0;
    assert!(!parsed.single_segment);
    assert_eq!(parsed.content_size, None);
}

#[test]
fn single_segment_forced_when_flag_and_window_covers_data() {
    let data = vec![0xAA; 100];
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        content_size: Some(100),
        magicbytes: true,
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::MIN),
        &settings,
        NeverCancelled,
    )
    .unwrap();
    let parsed = parse_header(&frame[4..]).unwrap().0;
    assert!(parsed.single_segment);
    assert_eq!(parsed.content_size, Some(100));
}

#[test]
fn multi_segment_when_window_smaller_than_data_even_with_flag() {
    let data = vec![0xAA; 3000];
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        content_size: Some(3000),
        magicbytes: true,
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        dict_id: None,
        strategy: None,
        ..Default::default()
    };
    let frame = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::MIN),
        &settings,
        NeverCancelled,
    )
    .unwrap();
    let parsed = parse_header(&frame[4..]).unwrap().0;
    assert!(!parsed.single_segment);
    assert_eq!(parsed.content_size, Some(3000));
}

#[test]
fn strategy_override_re_runs_adjust_and_changes_output() {
    let data = vec![0x5Au8; 131_072];
    let default_settings = no_dict_settings(&data);
    let mut override_settings = default_settings.clone();
    override_settings.strategy = Some(Strategy::BtUltra2);
    let default_frame =
        encode_frame_with_settings(&data, false, 3, None, &default_settings, NeverCancelled)
            .unwrap();
    let override_frame =
        encode_frame_with_settings(&data, false, 3, None, &override_settings, NeverCancelled)
            .unwrap();
    assert_ne!(
        default_frame, override_frame,
        "strategy override must change the emitted frame"
    );
    let mut decompressed = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: &override_frame,
            out: &mut decompressed,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )
    .unwrap();
    assert_eq!(decompressed, data);
}

#[test]
fn strategy_override_leaves_default_params_untouched() {
    // Re-running adjust_cparams for the unchanged strategy must be a no-op
    // (it is already run inside params_for_level_and_size).
    let base =
        params_for_level_and_size(3, 131_072, None, None, 0, ParamOverrides::default()).unwrap();
    let re = adjust_cparams(clamp_params(base), 131_072, 0);
    assert_eq!(re, base);
}

fn targetcblock_fixture_path(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/mt")
        .join(name)
}

fn plain_targetcblock_settings(data_len: usize) -> FrameSettings<'static> {
    FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(data_len as u64),
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: NonZeroU32::new(65536),
        dict_id: None,
        strategy: None,
        ..Default::default()
    }
}

#[test]
fn single_thread_target_cblock_byte_exact() {
    // Fixture: reference C plain single-thread (nbWorkers=0) encode of one fresh
    // 1536 KiB SplitMix64 0x5EED fill with targetCBlockSize=65536
    // (target/gen-targetcblock-fixtures.sh).
    use rand_core::SeedableRng;
    use rand_xoshiro::SplitMix64;
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let data = crate::compress::parity_fixtures::fill_deterministic_with(&mut rng, 1536 * 1024);
    let golden = std::fs::read(targetcblock_fixture_path(
        "mt-single-thread-targetcblock-l3-w17-t0.zst",
    ))
    .unwrap();
    let settings = plain_targetcblock_settings(data.len());
    let frame = encode_frame_with_settings(
        &data,
        false,
        3,
        Some(NonZeroU8::new(17).unwrap()),
        &settings,
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(frame, golden);
}

#[test]
fn empty_input_target_cblock_byte_exact() {
    // Fixture: reference C plain single-thread (nbWorkers=0) empty-input encode
    // with targetCBlockSize=65536 (target/gen-targetcblock-fixtures.sh).
    let data: &[u8] = &[];
    let golden = std::fs::read(targetcblock_fixture_path(
        "mt-single-thread-targetcblock-empty-l3-w17-t0.zst",
    ))
    .unwrap();
    let settings = plain_targetcblock_settings(0);
    let frame = encode_frame_with_settings(
        data,
        false,
        3,
        Some(NonZeroU8::new(17).unwrap()),
        &settings,
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(frame, golden);
}
