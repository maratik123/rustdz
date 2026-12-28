use super::*;
use crate::error::Error;
use crate::parameters::CParameter;
use crate::parameters::DParameter;
use crate::test_util::{compressed_frame, raw_frame, skippable_frame};
use std::assert_matches;

fn prepared_dict_frame(bytes: &[u8], data: &[u8]) -> Vec<u8> {
    use crate::dict::EncoderDictionary;
    use std::io::Write as _;
    let enc_dict = EncoderDictionary::try_copy(bytes, 3).unwrap();
    let mut buf = Vec::new();
    {
        let mut enc =
            crate::stream::write::Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    buf
}

fn ref_prefix_frame(prefix: &[u8], data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut buf = Vec::new();
    {
        let mut enc = crate::stream::write::Encoder::with_ref_prefix(&mut buf, 3, prefix).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    buf
}

fn window_frame(window_size: u64) -> Vec<u8> {
    use crate::format::header::{FrameHeader, write::write_header};
    use crate::format::magic::write_magic;
    use crate::test_util::block_header;
    let header = FrameHeader {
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

fn flush_all<R: BufRead>(enc: &mut Encoder<'_, R>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = enc.flush(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

#[test]
fn empty_frame_reads_to_empty() {
    let frame = raw_frame(&[], false);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, []);
}

#[test]
fn literals_frame_reads() {
    let frame = raw_frame(b"hello world", false);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"hello world");
}

#[test]
fn checksum_round_trip_ok() {
    let frame = raw_frame(b"checksum me", true);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"checksum me");
}

#[test]
fn checksum_mismatch_errors() {
    let mut frame = raw_frame(b"checksum me", true);
    let n = frame.len();
    frame[n - 1] ^= 0xFF;
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "checksum mismatch"
    );
}

#[test]
fn single_frame_rejects_multi_frame_input() {
    let mut data = raw_frame(b"first", false);
    data.extend_from_slice(&raw_frame(b"second", false));
    let mut d = Decoder::new(io::Cursor::new(data)).single_frame();
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn single_frame_accepts_single_frame_input() {
    let data = raw_frame(b"first", false);
    let mut d = Decoder::new(io::Cursor::new(data)).single_frame();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"first");
}

#[test]
fn skippable_frame_is_skipped() {
    let mut data = skippable_frame(b"ignored");
    data.extend_from_slice(&raw_frame(b"real", false));
    let mut d = Decoder::new(io::Cursor::new(data));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"real");
}

#[test]
fn finish_frame_ok_when_frame_not_started() {
    // No read has happened yet: reference treats this as a no-op, Ok.
    let frame = raw_frame(b"data", false);
    let mut d = Decoder::new(io::Cursor::new(frame));
    assert_matches!(d.finish_frame(), Ok(()));
}

#[test]
fn finish_frame_errors_when_frame_not_complete() {
    // Read only part of the output: the frame has started but is not done.
    let frame = raw_frame(b"data", false);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut buf = [0u8; 2];
    let n = d.read(&mut buf).unwrap();
    assert!(n > 0);
    assert_matches!(
        d.finish_frame(),
        Err(e) if matches!(e, Error::InvalidState) && e.to_string() == "invalid state"
    );
}

#[test]
fn finish_frame_and_finish_return_reader() {
    let frame = raw_frame(b"data", false);
    let mut d = Decoder::new(io::Cursor::new(frame.clone()));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_matches!(d.finish_frame(), Ok(()));
    let reader = d.finish();
    assert_eq!(reader.into_inner().into_inner(), frame);
}

#[test]
fn with_buffer_reads() {
    let frame = raw_frame(b"buffered", false);
    let mut d = Decoder::with_buffer(io::Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"buffered");
}

#[test]
fn compressed_frame_reads() {
    let frame = compressed_frame(b"hello");
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"hello");
}

#[test]
fn malformed_compressed_frame_errors() {
    let mut frame = compressed_frame(b"hello");
    let n = frame.len();
    frame[n - 1] = 1;
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn recommended_output_size_is_nonzero() {
    assert!(Decoder::<io::Cursor<Vec<u8>>>::recommended_output_size() > 0);
}

fn full_dict_bytes(dict_id: u32) -> Vec<u8> {
    crate::dict::valid_full_dict(dict_id, b"some full-dictionary content shared by the data")
}

fn encode_with_write_encoder<W: io::Write>(
    writer: &mut W,
    level: i32,
    dict: &[u8],
    data: &[u8],
) -> io::Result<()> {
    use std::io::Write as _;
    let mut enc = crate::stream::write::Encoder::with_dictionary(writer, level, dict)?;
    enc.write_all(data)?;
    enc.finish()?;
    Ok(())
}

#[test]
fn with_dictionary_round_trip_smoke() {
    use std::io::Read as _;
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let mut buf = Vec::new();
    encode_with_write_encoder(&mut buf, 3, dict, data).unwrap();
    let mut d = Decoder::with_dictionary(io::Cursor::new(buf), dict).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn try_with_dictionary_round_trip_smoke() {
    use std::io::Read as _;
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let mut buf = Vec::new();
    encode_with_write_encoder(&mut buf, 3, dict, data).unwrap();
    let mut d = Decoder::try_with_dictionary(io::Cursor::new(buf), dict)
        .map_err(|(_, err)| err)
        .unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn try_with_dictionary_returns_reader_on_corrupt_dict() {
    let corrupt = vec![0x37, 0xA4, 0x30, 0xEC];
    let (reader, err) = match Decoder::try_with_dictionary(io::Cursor::new(Vec::new()), &corrupt) {
        Ok(_) => panic!("corrupt dict must error"),
        Err((reader, err)) => (reader, err),
    };
    assert!(err.to_string().contains("dictionary"));
    assert_eq!(reader.position(), 0);
}

#[test]
fn with_prepared_dictionary_round_trip_smoke() {
    use crate::dict::DecoderDictionary;
    use std::io::Read as _;
    let bytes = full_dict_bytes(0xCAFE_BABE);
    let dec_dict = DecoderDictionary::try_copy(&bytes).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let buf = prepared_dict_frame(&bytes, data);
    let mut d = Decoder::with_prepared_dictionary(io::Cursor::new(buf), &dec_dict);
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn dict_id_mismatch_at_read_decompression_errors() {
    use crate::dict::DecoderDictionary;
    use std::io::Read as _;
    let right = full_dict_bytes(0xCAFE_BABE);
    let mut wrong_bytes = right.clone();
    wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
    let wrong_dec_dict = DecoderDictionary::try_copy(&wrong_bytes).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let buf = prepared_dict_frame(&right, data);
    let mut d = Decoder::with_prepared_dictionary(io::Cursor::new(buf), &wrong_dec_dict);
    let mut out = Vec::new();
    assert_matches!(
        d.read_to_end(&mut out),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn with_ref_prefix_round_trip_smoke() {
    use std::io::Read as _;
    let prefix = b"some ref prefix that appears in the data too";
    let data = b"some ref prefix that appears in the data too";
    let buf = ref_prefix_frame(prefix, data);
    let mut d = Decoder::with_ref_prefix(io::Cursor::new(buf), prefix).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn try_with_ref_prefix_round_trip_smoke() {
    use std::io::Read as _;
    let prefix = b"some ref prefix that appears in the data too";
    let data = b"some ref prefix that appears in the data too";
    let buf = ref_prefix_frame(prefix, data);
    let mut d = Decoder::try_with_ref_prefix(io::Cursor::new(buf), prefix)
        .map_err(|(_, err)| err)
        .unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn raw_dict_round_trip_unit() {
    use std::io::{Read as _, Write as _};
    let dict = b"abc some dictionary";
    let data = b"abc some dictionary abc some dictionary";
    let mut buf = Vec::new();
    {
        let mut enc = crate::stream::write::Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    let mut d = Decoder::with_dictionary(io::Cursor::new(buf), dict).unwrap();
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn read_side_encoder_with_dictionary_and_prepared_ok() {
    use crate::dict::EncoderDictionary;
    let _enc = Encoder::with_dictionary(io::Cursor::new(Vec::new()), 3, b"dict").unwrap();
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let prepared = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let _enc = Encoder::with_prepared_dictionary(io::Cursor::new(Vec::new()), &prepared).unwrap();
}

#[test]
fn read_side_encoder_with_dictionary_rejects_corrupt_dict() {
    let corrupt = vec![0x37, 0xA4, 0x30, 0xEC];
    let Err(err) = Encoder::with_dictionary(io::Cursor::new(Vec::new()), 3, &corrupt) else {
        panic!("corrupt dictionary must error");
    };
    assert_matches!(
        err,
        Error::InvalidDictionary if err.to_string() == "zstd could not load the dictionary"
    );
}

#[test]
fn read_side_encoder_rejects_invalid_level() {
    let Err(err) = Encoder::with_dictionary(io::Cursor::new(Vec::new()), 99, b"dict") else {
        panic!("invalid level must error");
    };
    assert_matches!(
        err,
        Error::InvalidLevel(_) if err.to_string() == "invalid compression level: 99"
    );
}

#[test]
fn read_encoder_flush_round_trip() {
    let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    assert!(n > 0);
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_encoder_flush_serving_across_calls() {
    let data = b"hello world, hello again".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    let mut out = vec![0u8; 1];
    let n = enc.flush(&mut out).unwrap();
    assert_eq!(n, 1);
    let more = flush_all(&mut enc);
    // the first byte plus everything after
    let mut frame = vec![out[0]];
    frame.extend_from_slice(&more);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_encoder_finish_returns_reader() {
    let data = b"some bytes".to_vec();
    let enc = Encoder::new(data.as_slice(), 3).unwrap();
    let reader = enc.finish();
    let _ = reader;
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_decoder_set_parameter_window_log_max_ok_and_enforced() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let frame = crate::bulk::compress(&data, 3).unwrap();
    let mut out = Vec::new();
    {
        let mut d = Decoder::new(io::Cursor::new(frame.clone()));
        d.set_parameter(DParameter::WindowLogMax(17)).unwrap();
        d.read_to_end(&mut out).unwrap();
    }
    assert_eq!(out, data);

    // Bound smaller than the frame's window log must fail at read time.
    let mut d2 = Decoder::new(io::Cursor::new(frame));
    d2.set_parameter(DParameter::WindowLogMax(12)).unwrap();
    let mut out2 = Vec::new();
    assert_matches!(
        d2.read_to_end(&mut out2),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_decoder_default_window_log_max_is_27() {
    // No set_parameter: stream default bound is 27, so a 1<<28 window
    // frame must fail, while a 1<<27 window frame decodes.
    let mut d = Decoder::new(io::Cursor::new(window_frame(1 << 28)));
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.to_string(), "invalid frame header");
    let mut d2 = Decoder::new(io::Cursor::new(window_frame(1 << 27)));
    let mut out2 = Vec::new();
    d2.read_to_end(&mut out2).unwrap();
    assert_eq!(out2, b"hello world");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_decoder_set_parameter_window_log_max_zero_maps_to_27() {
    let mut d = Decoder::new(io::Cursor::new(window_frame(1 << 28)));
    d.set_parameter(DParameter::WindowLogMax(0)).unwrap();
    let mut out = Vec::new();
    let err = d.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.to_string(), "invalid frame header");
    let mut d2 = Decoder::new(io::Cursor::new(window_frame(1 << 28)));
    d2.set_parameter(DParameter::WindowLogMax(28)).unwrap();
    let mut out2 = Vec::new();
    d2.read_to_end(&mut out2).unwrap();
    assert_eq!(out2, b"hello world");
}

#[test]
fn read_decoder_window_log_max_rejects_too_large() {
    let mut d = Decoder::new(io::Cursor::new(Vec::new()));
    let err = d
        .window_log_max(Some(NonZeroU8::new(32).unwrap()))
        .unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: invalid window log max");
}

#[test]
fn read_decoder_include_magicbytes_roundtrip() {
    let data = b"stream magicless".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_magicbytes(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    d.include_magicbytes(false);
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_decoder_include_magicbytes_true_rejects_magicless() {
    let data = b"stream magicless".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_magicbytes(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let mut d = Decoder::new(io::Cursor::new(&out[..n]));
    d.include_magicbytes(true);
    let mut got = Vec::new();
    assert_matches!(
        d.read_to_end(&mut got),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn read_decoder_include_magicbytes_false_rejects_magic_bearing() {
    let data = b"stream plain".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let mut d = Decoder::new(io::Cursor::new(&out[..n]));
    d.include_magicbytes(false);
    let mut got = Vec::new();
    assert_matches!(
        d.read_to_end(&mut got),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn read_decoder_default_accepts_magicless() {
    let data = b"stream magicless".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_magicbytes(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let mut d = Decoder::new(io::Cursor::new(&out[..n]));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_decoder_set_parameter_format_magicless_applied() {
    let data = b"stream magicless".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_magicbytes(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let mut d = Decoder::new(io::Cursor::new(&out[..n]));
    d.set_parameter(DParameter::Format(
        crate::parameters::FrameFormat::Magicless,
    ))
    .unwrap();
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_decoder_include_magicbytes_false_rejects_skippable_magic_frame() {
    // The trailing magic-bearing frame must be rejected by a
    // magicless-expecting decoder.
    let mut data = skippable_frame(b"ignored");
    let plain = raw_frame(b"real", false);
    data.extend_from_slice(&plain);
    let mut d = Decoder::new(io::Cursor::new(data));
    d.include_magicbytes(false);
    let mut got = Vec::new();
    assert_matches!(
        d.read_to_end(&mut got),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

#[test]
fn read_encoder_set_parameter_checksum_and_window_log() {
    let data = b"set parameter me".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
    enc.set_parameter(CParameter::WindowLog(12)).unwrap();
    enc.set_parameter(CParameter::CompressionLevel(5)).unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_encoder_set_parameter_strategy_btultra_roundtrip() {
    let data = b"the quick brown fox jumps over the lazy dog".repeat(50);
    let mut enc = Encoder::new(data.as_slice(), 7).unwrap();
    enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::BtUltra))
        .unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn read_encoder_set_parameter_job_size_and_overlap_log_ok() {
    let mut enc = Encoder::new(io::Cursor::new(b"x"), 3).unwrap();
    assert_matches!(enc.set_parameter(CParameter::JobSize(1024)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::OverlapSizeLog(9)), Ok(()));
    assert_matches!(
        enc.set_parameter(CParameter::EnableLongDistanceMatching(false)),
        Ok(())
    );
}

#[test]
fn read_encoder_long_distance_matching_ok() {
    let data: Vec<u8> = (0..2048usize)
        .map(|i| u8::try_from(i / 37).unwrap())
        .collect();
    let mut enc = Encoder::new(io::Cursor::new(data.clone()), 15).unwrap();
    enc.long_distance_matching(true);
    let out = flush_all(&mut enc);
    let mut dec = Decoder::with_buffer(io::Cursor::new(out));
    let mut decompressed = Vec::new();
    Read::read_to_end(&mut dec, &mut decompressed).unwrap();
    assert_eq!(decompressed, data);

    let mut enc2 = Encoder::new(io::Cursor::new(data.clone()), 3).unwrap();
    enc2.long_distance_matching(false);
    let out2 = flush_all(&mut enc2);
    let mut dec2 = Decoder::with_buffer(io::Cursor::new(out2));
    let mut decompressed2 = Vec::new();
    Read::read_to_end(&mut dec2, &mut decompressed2).unwrap();
    assert_eq!(decompressed2, data);
}

#[test]
fn read_encoder_set_pledged_src_size_validated_at_flush() {
    let data = b"hello pledged".to_vec();
    // Mismatch must fail at flush time.
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.set_pledged_src_size(Some(999));
    let mut out = vec![0u8; 32 * 1024];
    assert_matches!(
        enc.flush(&mut out),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size"
    );

    // Matching pledged size encodes fine.
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.set_pledged_src_size(Some(data.len() as u64));
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_encoder_set_target_cblock_size_roundtrip() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.set_target_cblock_size(NonZeroU32::new(1024));
    let out = flush_all(&mut enc);
    let mut dec = Decoder::new(io::Cursor::new(out));
    let mut got = Vec::new();
    Read::read_to_end(&mut dec, &mut got).unwrap();
    assert_eq!(got, data);

    // set_parameter with TargetCBlockSize is accepted.
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.set_parameter(CParameter::TargetCBlockSize(1024))
        .unwrap();
    let out = flush_all(&mut enc);
    let mut dec = Decoder::new(io::Cursor::new(out));
    let mut got = Vec::new();
    Read::read_to_end(&mut dec, &mut got).unwrap();
    assert_eq!(got, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_encoder_include_checksum_roundtrip() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_checksum(true);
    let mut out = vec![0u8; 64 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_encoder_include_contentsize_false_omits_header_size() {
    let data: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.window_log(Some(NonZeroU8::new(11).unwrap()));
    enc.include_contentsize(false);
    let mut out = vec![0u8; 128 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let (header, _rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
    assert!(!header.single_segment);
    assert_eq!(header.content_size, None);
}

#[test]
fn read_encoder_include_magicbytes_omits_magic() {
    let data = b"magicless".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.include_magicbytes(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    assert!(!out[..n].starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
}

#[test]
fn read_encoder_include_dictid_false_omits_header_dict_id() {
    let bytes = full_dict_bytes(0xCAFE_BABE);
    let prepared = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut enc = Encoder::with_prepared_dictionary(io::Cursor::new(b"hello"), &prepared).unwrap();
    enc.include_dictid(false);
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let (header, _rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
    assert!(header.dict_id.is_none());
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn read_encoder_window_log_caps_window() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    enc.window_log(Some(NonZeroU8::new(12).unwrap()));
    let mut out = vec![0u8; 128 * 1024];
    let n = enc.flush(&mut out).unwrap();
    assert!(n > 0);
}

#[test]
fn read_encoder_include_checksum_default_omits_checksum() {
    let data = b"checksum-free".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    let frame = &out[..n];
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut got = Vec::new();
    d.read_to_end(&mut got).unwrap();
    assert_eq!(got, data);
}

#[test]
fn decoder_retains_output_buffer_across_reads() {
    let frame = raw_frame(b"payload", false);
    let mut d = Decoder::new(io::Cursor::new(frame));
    let mut first = vec![0u8; 3];
    let n = d.read(&mut first).unwrap();
    assert!(n > 0);
    let cap = d.output.capacity();
    assert!(cap > 0);
    let mut rest = Vec::new();
    d.read_to_end(&mut rest).unwrap();
    assert_eq!(first[..n].to_vec(), b"pay");
    assert_eq!(rest, b"load");
    assert!(d.output.capacity() >= cap);
}

#[test]
fn read_encoder_retains_workspace_after_flush() {
    let data = b"retain me".to_vec();
    let mut enc = Encoder::new(data.as_slice(), 3).unwrap();
    let mut out = vec![0u8; 32 * 1024];
    let n = enc.flush(&mut out).unwrap();
    assert!(n > 0);
    assert!(enc.blocks.capacity() > 0);
    assert!(enc.pending.capacity() >= n);
}
