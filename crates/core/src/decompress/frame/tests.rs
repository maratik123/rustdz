use super::*;
use crate::cancel::CancelFlag;
use crate::dict::DecoderDictionary;
use crate::test_util::{
    block_header, direct_tree, encode_stream, prepared_dict_settings, raw_dict_settings,
    raw_frame_no_fcs, synthetic_slack_frame,
};
use crate::workspace::DecompressWorkspace;
use std::assert_matches;
use std::borrow::Cow;

fn decompress_full(data: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    decompress_frame_with_dict(
        DecompressInput {
            data,
            out,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )
}

fn assert_decompress_err(data: &[u8], out: &mut Vec<u8>) {
    assert_matches!(
        decompress_full(data, out),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}

fn decompress_with_max_window_size(
    data: &[u8],
    max_window_size: Option<u64>,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data,
            out: &mut out,
            expected_dict_id: None,
            dict: None,
            max_window_size,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )?;
    Ok(out)
}

#[test]
fn max_window_size_exact_byte_cap() {
    use crate::format::header::write::write_header;
    use crate::format::magic::write_magic;
    fn window_frame(window_size: u64) -> Vec<u8> {
        let header = crate::format::header::FrameHeader {
            window_size,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut frame = Vec::new();
        write_magic(&mut frame);
        write_header(&header, &mut frame).unwrap();
        frame.extend_from_slice(&block_header(true, 0, 11));
        frame.extend_from_slice(b"hello world");
        frame
    }
    let frame = window_frame(1 << 27);
    assert_eq!(
        decompress_with_max_window_size(&frame, Some(1 << 27)).unwrap(),
        b"hello world".to_vec()
    );
    assert_matches!(
        decompress_with_max_window_size(&frame, Some((1 << 27) - 1)),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    assert_eq!(
        decompress_with_max_window_size(&frame, None).unwrap(),
        b"hello world".to_vec()
    );
}

#[test]
fn compressed_block_with_trailing_slack_is_rejected() {
    let mut out = Vec::new();
    let result = decompress_full(&synthetic_slack_frame(&[0xFF]), &mut out);
    assert_matches!(result, Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block");
}

fn compressed_block_body(weights: &[u8], symbols: &[u8], treeless: bool) -> Vec<u8> {
    let stream = encode_stream(weights, symbols);
    let mut body = Vec::new();
    let regenerated = u32::try_from(symbols.len()).unwrap();
    let (kind, tree) = if treeless {
        (3u32, Vec::new())
    } else {
        (2u32, direct_tree(&weights[..weights.len() - 1]))
    };
    // literals header is followed by the literals section (tree + stream):
    // the "compressed" field counts the whole section.
    let compressed = u32::try_from(tree.len() + stream.len()).unwrap();
    // literals header: 2 bits type + 2 bits size_format (0) + 10 bits regenerated + 10 bits compressed
    let v = kind | (regenerated << 4) | (compressed << 14);
    body.extend_from_slice(&v.to_le_bytes()[..3]);
    body.extend_from_slice(&tree);
    body.extend_from_slice(&stream);
    body.push(0x00); // no sequences
    body
}

fn treeless_frame(weights: &[u8], first: &[u8], second: &[u8]) -> Vec<u8> {
    let body1 = compressed_block_body(weights, first, false);
    let body2 = compressed_block_body(weights, second, true);
    let size1 = u32::try_from(body1.len()).unwrap();
    let size2 = u32::try_from(body2.len()).unwrap();
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00]; // magic, header (window 1024)
    data.extend_from_slice(&block_header(false, 2, size1));
    data.extend_from_slice(&body1);
    data.extend_from_slice(&block_header(true, 2, size2));
    data.extend_from_slice(&body2);
    data
}

#[test]
fn declared_content_size_above_literals_sum_errors() {
    // non-single-segment, FCS=3 (8-byte field), one Raw block of 5 bytes,
    // declared content size 2 -> must fail fast with InvalidHeader.
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0xC0, 0x00];
    data.extend_from_slice(&2u64.to_le_bytes());
    let v = 1u32 | (5u32 << 3);
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.extend_from_slice(b"12345");
    let mut out = Vec::new();
    let result = decompress_full(&data, &mut out);
    assert_matches!(result, Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header");
    assert_eq!(out, Vec::<u8>::new());
}

#[test]
fn treeless_block_in_second_block_decompresses() {
    let weights = [1u8, 1u8, 2u8];
    let data = treeless_frame(&weights, &[0, 1, 0, 1], &[0, 1, 0, 1, 0, 1]);
    let mut out = Vec::new();
    let len = decompress_full(&data, &mut out).unwrap();
    assert_eq!(out, [0, 1, 0, 1, 0, 1, 0, 1, 0, 1]);
    assert_eq!(len, data.len());
}

#[test]
fn treeless_block_without_previous_compressed_block_errors() {
    let weights = [1u8, 1u8, 2u8];
    let body = compressed_block_body(&weights, &[0, 1], true);
    let size = u32::try_from(body.len()).unwrap();
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    data.extend_from_slice(&block_header(true, 2, size));
    data.extend_from_slice(&body);
    let mut out = Vec::new();
    let result = decompress_full(&data, &mut out);
    assert_matches!(result, Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block");
}

#[test]
fn frame_with_dict_id_matches_and_mismatches() {
    use crate::compress::encode_frame_with_settings;
    use crate::dict::EncoderDictionary;
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let data = b"hello world";
    let frame = encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &prepared_dict_settings(&dict, data),
        NeverCancelled,
    )
    .unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0xCAFE_BABE));

    let mut out = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: &frame,
            out: &mut out,
            expected_dict_id: NonZeroU32::new(0xCAFE_BABE),
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )
    .unwrap();
    assert_eq!(out, data);

    let mut out2 = Vec::new();
    assert_matches!(
        decompress_frame_with_dict(
            DecompressInput {
                data: &frame,
                out: &mut out2,
                expected_dict_id: NonZeroU32::new(0x1234_5678),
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
}

#[test]
fn raw_dict_frame_has_no_dict_id_check() {
    use crate::compress::encode_frame_with_settings;
    let data = b"hello world";
    let frame = encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &raw_dict_settings(b"raw", data),
        NeverCancelled,
    )
    .unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());

    let out =
        crate::test_util::decompress_golden(&frame, Some(NonZeroU32::new(0x1234_5678).unwrap()));
    assert_eq!(out, data);
}

#[test]
fn raw_dict_roundtrip_through_decompress_all() {
    use crate::compress::encode_frame_with_settings;
    use crate::dict::DictState;
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let settings = raw_dict_settings(dict, data);
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert!(header.dict_id.is_none());

    let out = decompress_all_with_dict(
        &frame,
        false,
        Some(&DictState::Raw(Cow::Borrowed(dict))),
        None,
        None,
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(out, data);
}

#[test]
fn prepared_dict_roundtrip_through_decompress_all() {
    use crate::compress::encode_frame_with_settings;
    use crate::dict::{DictState, EncoderDictionary};
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let settings = prepared_dict_settings(&dict, data);
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let r = &frame[4..];
    let (header, _) = parse_header(r).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0xCAFE_BABE));

    let out = decompress_all_with_dict(
        &frame,
        false,
        Some(&DictState::Prepared(&dict)),
        None,
        None,
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(out, data);
}

#[test]
fn prepared_dict_with_wrong_dict_id_errors() {
    use crate::compress::encode_frame_with_settings;
    use crate::dict::{DictState, EncoderDictionary};
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut wrong_bytes = bytes.clone();
    wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
    let wrong = EncoderDictionary::try_copy(&wrong_bytes, 3).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let settings = prepared_dict_settings(&dict, data);
    let frame =
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
    let out = decompress_all_with_dict(
        &frame,
        false,
        Some(&DictState::Prepared(&wrong)),
        None,
        None,
        NeverCancelled,
    );
    assert_matches!(out, Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header");
}

#[test]
fn compressed_block_without_slack_decodes() {
    let mut out = Vec::new();
    let len = decompress_full(&synthetic_slack_frame(&[]), &mut out).unwrap();
    assert_eq!(out, [0xAA, 0xBB, 0xCC, 0xDD]);
    assert_eq!(len, synthetic_slack_frame(&[]).len());
}
/// Phase 3.4 P1.5a.2: a treeless block with `size_format=2` (14-bit sizes,
/// lhlCode=2) must decode via 4-stream `decode_stream_4`.
const GOLDEN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/parity/text-l3-2mb.zst"
));

fn build_four_stream_section(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
    let n = symbols.len();
    let segment_size = n.div_ceil(4);
    let mut segments: Vec<Vec<u8>> = Vec::new();
    let mut offset = 0usize;
    while offset < n {
        let end = (offset + segment_size).min(n);
        segments.push(encode_stream(weights, &symbols[offset..end]));
        offset = end;
    }
    let mut body = Vec::new();
    for seg in &segments[..3] {
        body.extend_from_slice(&u16::try_from(seg.len()).unwrap().to_le_bytes());
    }
    for seg in &segments {
        body.extend_from_slice(seg);
    }
    body
}

#[test]
fn treeless_size_format_2_four_stream_decodes() {
    let weights = [1u8, 1u8, 2u8];
    let symbols: Vec<u8> = (0..16).map(|i| i % 3).collect();
    let section = build_four_stream_section(&weights, &symbols);
    let mut out = Vec::new();
    let decoded = decode_treeless_literals(
        &section,
        u32::try_from(symbols.len()).unwrap(),
        u32::try_from(section.len()).unwrap(),
        &weights,
        2,
        &mut out,
    );
    assert_matches!(decoded, Ok(_), "4-stream treeless block must decode");
}

#[test]
fn cancelled_flag_aborts_multi_block_decode() {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
    let flag = CancelFlag::default();
    flag.cancel();
    let mut out = Vec::new();
    let result = decompress_frame_with_dict(
        DecompressInput {
            data: &frame,
            out: &mut out,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: &flag,
        },
        &mut DecompressWorkspace::new(),
    );
    assert_matches!(result, Err(e) if matches!(e, Error::Cancelled) && e.to_string() == "operation cancelled");
}

#[test]
fn reused_workspace_window_does_not_leak_previous_frame() {
    let first_data: Vec<u8> = std::iter::repeat_n(b'a', 200_000).collect();
    let second_data: Vec<u8> = std::iter::repeat_n(b'b', 200_000).collect();
    let first_frame = crate::compress::encode_frame(&first_data, false, 3).unwrap();
    let second_frame = crate::compress::encode_frame(&second_data, false, 3).unwrap();
    let mut workspace = DecompressWorkspace::new();
    let mut first_out = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: &first_frame,
            out: &mut first_out,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut workspace,
    )
    .unwrap();
    assert_eq!(first_out, first_data);
    let mut second_out = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: &second_frame,
            out: &mut second_out,
            expected_dict_id: None,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut workspace,
    )
    .unwrap();
    assert_eq!(second_out, second_data);
}

#[test]
fn skippable_magic_short_and_out_of_range() {
    assert_eq!(skippable_magic(&[]), None);
    assert_eq!(skippable_magic(&[1, 2, 3]), None);
    assert_eq!(skippable_magic(&0x184D_2A4F_u32.to_le_bytes()), None);
    assert_eq!(skippable_magic(&0x184D_2A60_u32.to_le_bytes()), None);
    assert_eq!(
        skippable_magic(&0x184D_2A50_u32.to_le_bytes()),
        Some(0x184D_2A50)
    );
    assert_eq!(
        skippable_magic(&0x184D_2A5F_u32.to_le_bytes()),
        Some(0x184D_2A5F)
    );
}

#[test]
fn skip_skippable_short_and_truncated() {
    assert_matches!(skip_skippable(&[1, 2]), Ok(None));
    assert_matches!(
        skip_skippable(&0x184D_2A50_u32.to_le_bytes()),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    let mut truncated = Vec::new();
    truncated.extend_from_slice(&0x184D_2A50_u32.to_le_bytes());
    truncated.extend_from_slice(&10u32.to_le_bytes());
    truncated.extend_from_slice(&[0x01, 0x02]);
    assert_matches!(skip_skippable(&truncated), Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header");
}

#[test]
fn never_flag_decodes_multi_block_frame_normally() {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push(b'a' + (i % 4) as u8);
    }
    let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
    let mut out = Vec::new();
    let len = decompress_full(&frame, &mut out).unwrap();
    assert!(len > 0);
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn treeless_size_format_2_frame_decodes() {
    let mut out = Vec::new();
    decompress_full(GOLDEN, &mut out).expect("frame with treeless size_format=2 block must decode");
}
#[test]
fn upper_bound_empty_is_none() {
    assert_eq!(upper_bound(&[], None), None);
}

#[test]
fn upper_bound_exact_size_when_recorded() {
    let data = b"hello world";
    let frame = crate::compress::encode_frame(data, false, 3).unwrap();
    let ub = upper_bound(&frame, None).unwrap();
    assert_eq!(ub, data.len());
}

#[test]
fn upper_bound_unknown_content_size_sums_block_sizes() {
    let frame = raw_frame_no_fcs(b"12345", true);
    let ub = upper_bound(&frame, None).unwrap();
    assert_eq!(ub, 5);
}

#[test]
fn upper_bound_compressed_block_regenerated_only() {
    let frame = synthetic_slack_frame(&[]);
    let ub = upper_bound(&frame, None).unwrap();
    assert_eq!(ub, 4);
}

#[test]
fn upper_bound_skippable_then_frame() {
    let frame = raw_frame_no_fcs(b"hello", true);
    let payload = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let mut data = Vec::new();
    data.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
    data.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    data.extend_from_slice(&payload);
    data.extend_from_slice(&frame);
    let ub = upper_bound(&data, None).unwrap();
    assert_eq!(ub, 5);
}

#[test]
fn upper_bound_short_data_is_none() {
    assert_eq!(upper_bound(&[1, 2, 3], None), None);
}

#[test]
fn upper_bound_bad_block_header_is_none() {
    // magic + header + fewer than 3 block-header bytes
    let data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x01];
    assert_eq!(upper_bound(&data, None), None);
}

#[test]
fn upper_bound_checksum_with_missing_bytes_is_none() {
    // header with checksum bit: descriptor 0x04 (bit 2), window 1024, FCS unknown
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
    data.extend_from_slice(&[0x04, 0x00]);
    let v = 1u32 | (2u32 << 3);
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.extend_from_slice(b"ab");
    // only 2 bytes after the block, but checksum needs 4
    assert_eq!(upper_bound(&data, None), None);
}

#[test]
fn upper_bound_checksum_frame_steps_over_checksum() {
    // header with checksum bit; block consumes 2 bytes; then 4 checksum bytes follow
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
    data.extend_from_slice(&[0x04, 0x00]);
    let v = 1u32 | (2u32 << 3);
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.extend_from_slice(b"ab");
    data.extend_from_slice(&[0, 0, 0, 0]);
    let ub = upper_bound(&data, None).unwrap();
    assert_eq!(ub, 2);
}

#[test]
fn upper_bound_rle_block_sums_size() {
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
    data.extend_from_slice(&[0x00, 0x00]);
    let v = 1u32 | (1u32 << 1) | (5u32 << 3); // last, kind=Rle, size=5
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.push(0x41); // RLE byte
    let ub = upper_bound(&data, None).unwrap();
    assert_eq!(ub, 5);
}
#[cfg(test)]
mod magicless_tests {
    use super::super::*;
    use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};

    fn magicless_frame(data: &[u8]) -> Vec<u8> {
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: false,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            ..Default::default()
        };
        let frame =
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
        assert!(!frame.starts_with(&crate::format::magic::MAGIC));
        frame
    }

    #[test]
    fn magicless_frame_roundtrips() {
        let data = b"hello world";
        let frame = magicless_frame(data);
        let out = crate::test_util::decompress_golden(&frame, None);
        assert_eq!(out, data);
    }

    #[test]
    fn magicless_frame_through_decompress_all() {
        let data = b"hello world, magicless";
        let frame = magicless_frame(data);
        let out = decompress_all(&frame, true).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn invalid_frame_still_errors() {
        let mut out = Vec::new();
        // Descriptor with reserved bit set — neither magic nor a valid magicless header.
        let data = [0x08, 0x00, 0x00];
        super::assert_decompress_err(&data, &mut out);
        // Too short to parse as a magicless header.
        let data = [0x00];
        super::assert_decompress_err(&data, &mut out);
    }
}

// FUZ-style dict (id 1, reps 4/4/4, content A*16): Huffman 80 10,
// three FSE stubs f0 03, then reps and content.
fn fuz_dict_bytes() -> Vec<u8> {
    let mut d = vec![
        0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4, 0,
        0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
    ];
    d.extend_from_slice(&[0x41; 16]);
    d
}

fn frame_with_dict_id1(body: &[u8]) -> Vec<u8> {
    let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
    f.extend_from_slice(body);
    f
}

fn decode_with_prepared_dict_bulk(frame: &[u8], dict_bytes: &[u8]) -> Result<Vec<u8>, Error> {
    use crate::dict::DecoderDictionary;
    let dict = DecoderDictionary::try_new(dict_bytes).unwrap();
    decompress_all_with_dict(
        frame,
        false,
        Some(&DictState::DecoderPrepared(&dict)),
        None,
        None,
        NeverCancelled,
    )
}

#[test]
fn dict_reps_discriminate_first_block_bulk() {
    // One literal X + RLE sequence LL=1, OF=0 (uses dict rep[0]=4),
    // ML=5 (8 bytes). Dict reps give XAAAXAAAX; REP_START[0]=1 would
    // give XXXXXXXXX.
    let frame = frame_with_dict_id1(&[
        0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
    ]);
    let out = decode_with_prepared_dict_bulk(&frame, &fuz_dict_bytes()).unwrap();
    assert_eq!(out, b"XAAAXAAAX");
}

#[test]
fn first_block_mode3_uses_dict_tables_bulk() {
    use crate::compress::fse::write_ncount_body;
    // Single-symbol FSE tables (log 5): OF=0, ML=5, LL=0. Content is
    // distinct so rep[1]=7 (not REP_START[1]=4) is observable.
    let mut entropy = vec![0x80, 0x10];
    let mut off = Vec::new();
    let mut n = vec![0i16; 32];
    n[0] = 32;
    write_ncount_body(&mut off, &n, 31, 5).unwrap();
    entropy.extend_from_slice(&off);
    let mut ml = Vec::new();
    let mut n = vec![0i16; 53];
    n[5] = 32;
    write_ncount_body(&mut ml, &n, 52, 5).unwrap();
    entropy.extend_from_slice(&ml);
    let mut ll = Vec::new();
    let mut n = vec![0i16; 36];
    n[0] = 32;
    write_ncount_body(&mut ll, &n, 35, 5).unwrap();
    entropy.extend_from_slice(&ll);
    for r in [4u32, 7, 3] {
        entropy.extend_from_slice(&r.to_le_bytes());
    }
    let mut dict = vec![0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0];
    dict.extend_from_slice(&entropy);
    dict.extend_from_slice(b"0123456789ABCDEF");
    // Raw literals 0, one mode-0xFC sequence, zero initial states,
    // end mark: LL=0, OF=0 -> offset rep[1]=7, ML=8.
    let frame = frame_with_dict_id1(&[0x2d, 0x00, 0x00, 0x00, 0x01, 0xfc, 0x00, 0x80]);
    let out = decode_with_prepared_dict_bulk(&frame, &dict).unwrap();
    assert_eq!(out, b"9ABCDEF9");
}

#[test]
fn first_block_treeless_uses_dict_huffman_bulk() {
    // Dict Huffman weights [1,1]: treeless stream 03 decodes byte 1.
    let frame = frame_with_dict_id1(&[0x2d, 0x00, 0x00, 0x13, 0x40, 0x00, 0x03, 0x00]);
    let out = decode_with_prepared_dict_bulk(&frame, &fuz_dict_bytes()).unwrap();
    assert_eq!(out, vec![1]);
}

#[test]
fn second_block_uses_its_own_tables_and_reps_bulk() {
    // Block 1 (non-last): literal X + RLE LL=1, OF=2 (explicit offset 3),
    // ML=5. Block 2 (last): literal Y + LL/ML mode 3 (reuse block 1),
    // OF RLE 0 -> offset = block 1 rep[0]=3, not dict rep[0]=4.
    let mut dict = fuz_dict_bytes();
    dict[28..].copy_from_slice(b"ABCDEFGHIJKLMNOP");
    let frame = frame_with_dict_id1(&[
        0x44, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x02, 0x05, 0x06, 0x35, 0x00, 0x00, 0x08,
        0x59, 0x01, 0xdc, 0x00, 0x01,
    ]);
    let out = decode_with_prepared_dict_bulk(&frame, &dict).unwrap();
    assert_eq!(out, b"XOPXOPXOPYOPYOPYOP");
}

#[test]
fn raw_dict_preserves_rep_start_bulk() {
    // Same body as the discriminating frame, but header dict ID 0 and a
    // raw dict: no entropy seeding, so REP_START[0]=1 -> all X.
    let mut frame = frame_with_dict_id1(&[
        0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
    ]);
    frame[6..10].fill(0);
    let dict = [0x41u8; 16];
    let out = decompress_all_with_dict(
        &frame,
        false,
        Some(&DictState::Raw(Cow::Borrowed(&dict))),
        None,
        None,
        NeverCancelled,
    )
    .unwrap();
    assert_eq!(out, b"XXXXXXXXX");
}

#[test]
fn seed_dict_entropy_raw_and_none_are_noop() {
    let mut workspace = DecompressWorkspace::new();
    let mut last: Option<RepeatTables> = None;
    seed_dict_entropy(None, &mut workspace, &mut last).unwrap();
    assert_eq!(workspace.huf_weights, Vec::<u8>::new());
    assert!(last.is_none());
    let raw = DictState::Raw(Cow::Borrowed(b"raw"));
    seed_dict_entropy(Some(&raw), &mut workspace, &mut last).unwrap();
    assert_eq!(workspace.huf_weights, Vec::<u8>::new());
    assert!(last.is_none());
}

#[test]
fn seed_dict_entropy_prepared_seeds_weights_and_tables() {
    use crate::dict::DecoderDictionary;
    let bytes = fuz_dict_bytes();
    let dict = DecoderDictionary::try_new(&bytes).unwrap();
    let state = DictState::DecoderPrepared(&dict);
    let mut workspace = DecompressWorkspace::new();
    let mut last: Option<RepeatTables> = None;
    seed_dict_entropy(Some(&state), &mut workspace, &mut last).unwrap();
    assert_eq!(workspace.huf_weights, vec![1, 1]);
    assert!(last.is_some());
    let tables = last.unwrap();
    assert_eq!(tables.rep, [4, 4, 4]);
}

fn corrupt_prepared_dict() -> DecoderDictionary<'static> {
    use crate::dict::DecoderDictionary;
    use crate::dict::prepared::{DDict, DictBytes, DictInner};
    // Full-magic flag set manually: construction via try_new would reject
    // this truncated entropy header, so build the inner directly.
    DecoderDictionary {
        ddict: DDict {
            inner: DictInner {
                bytes: DictBytes::Owned(vec![0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80]),
                full_magic: true,
                dict_id: 1,
                content_offset: 9,
            },
        },
    }
}

#[test]
fn seed_dict_entropy_corrupt_header_errors_invalid_dictionary() {
    let dict = corrupt_prepared_dict();
    let mut workspace = DecompressWorkspace::new();
    let mut last: Option<RepeatTables> = None;
    assert_matches!(
        seed_dict_entropy(Some(&DictState::DecoderPrepared(&dict)), &mut workspace, &mut last),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn corrupt_prepared_dict_header_errors_bulk() {
    let dict = corrupt_prepared_dict();
    let frame = frame_with_dict_id1(&[
        0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
    ]);
    assert_matches!(
        decompress_all_with_dict(
            &frame,
            false,
            Some(&DictState::DecoderPrepared(&dict)),
            None,
            None,
            NeverCancelled,
        ),
        Err(e) if matches!(e, Error::InvalidDictionary)
            && e.to_string() == "zstd could not load the dictionary"
    );
}
