use std::assert_matches;
use std::num::NonZeroU8;
use std::num::NonZeroU32;

use super::*;
use crate::cancel::NeverCancelled;
use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};
use crate::dict::{DictState, EncoderDictionary};
use crate::error::Error;
#[cfg(feature = "parallel")]
use crate::parallel::SequentialExecutor;
use crate::parameters::{CParameter, DParameter, FrameFormat};
use std::borrow::Cow;
#[cfg(feature = "parallel")]
use std::sync::Arc;

use super::encoder::Mode;
#[cfg(feature = "parallel")]
use crate::stream::sync_parallel::ParallelState;

#[cfg(feature = "parallel")]
fn parallel_state<'a, W>(enc: &'a Encoder<'_, W>) -> Option<&'a ParallelState> {
    match &enc.mode {
        Mode::Parallel { state, .. } => state.as_ref(),
    }
}

#[cfg(feature = "parallel")]
fn parallel_state_mut<'a, W>(enc: &'a mut Encoder<'_, W>) -> Option<&'a mut ParallelState> {
    match &mut enc.mode {
        Mode::Parallel { state, .. } => state.as_mut(),
    }
}

#[cfg(feature = "parallel")]
fn mt_salt_pool_states<W>(enc: &Encoder<'_, W>) -> Vec<(u64, u32)> {
    match &enc.mode {
        Mode::Parallel { mt_salt_pool, .. } => mt_salt_pool.states(),
    }
}

#[cfg(feature = "parallel")]
fn mt_workspace_state<W>(enc: &Encoder<'_, W>) -> (u64, u32) {
    match &enc.mode {
        Mode::Parallel { mt_workspace, .. } => (
            mt_workspace.row_hash_salt,
            mt_workspace.row_hash_salt_entropy,
        ),
    }
}

fn encode_frame(data: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(data).unwrap();
        enc.flush().unwrap();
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

fn encode_frame_with_parameter(data: &[u8], parameter: CParameter) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_parameter(parameter).unwrap();
        enc.write_all(data).unwrap();
        enc.flush().unwrap();
    }
    buf
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_set_parameter_checksum_flag_roundtrip() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read, Write};
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_set_parameter_compression_level_and_window_log() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::CompressionLevel(5)).unwrap();
    enc.set_parameter(CParameter::WindowLog(12)).unwrap();
}

#[test]
fn encoder_set_parameter_compression_level_rejects_invalid() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    let err = enc
        .set_parameter(CParameter::CompressionLevel(100))
        .unwrap_err();
    assert_eq!(err.to_string(), "invalid compression level: 100");
}

#[test]
fn encoder_set_parameter_window_log_rejects_too_large() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    let err = enc.set_parameter(CParameter::WindowLog(32)).unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: invalid window log");
}

#[test]
fn encoder_set_parameter_strategy_btultra_roundtrip() {
    let data = b"the quick brown fox jumps over the lazy dog".repeat(50);
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 7).unwrap();
        enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::BtUltra))
            .unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let mut dec = crate::stream::read::Decoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    io::Read::read_to_end(&mut dec, &mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_set_parameter_content_size_flag() {
    let data = b"hello world".to_vec();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_parameter(CParameter::ContentSizeFlag(false))
            .unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let mut dec = crate::stream::read::Decoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    io::Read::read_to_end(&mut dec, &mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_set_parameter_format_magicless_omits_magic() {
    let data = b"hello world".to_vec();
    let buf = encode_frame_with_parameter(&data, CParameter::Format(FrameFormat::Magicless));
    assert_ne!(&buf[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
}

#[test]
fn encoder_set_parameter_format_one_keeps_magic() {
    let data = b"hello world".to_vec();
    let buf = encode_frame_with_parameter(&data, CParameter::Format(FrameFormat::One));
    assert_eq!(&buf[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
}

#[test]
fn encoder_set_parameter_job_size_and_overlap_log_ok() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    // JobSize/OverlapSizeLog are MT-only but accepted silently (no MT error).
    assert_matches!(enc.set_parameter(CParameter::JobSize(1024)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::OverlapSizeLog(1)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::DictIdFlag(false)), Ok(()));
    assert_matches!(
        enc.set_parameter(CParameter::EnableLongDistanceMatching(true)),
        Ok(())
    );
}

#[test]
fn encoder_long_distance_matching_ok() {
    let mut enc = Encoder::new(Vec::new(), 15).unwrap();
    enc.long_distance_matching(true);
    let data: Vec<u8> = (0..2048usize)
        .map(|i| u8::try_from(i / 37).unwrap())
        .collect();
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let out = enc.get_ref().clone();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.write_all(&out).unwrap();
    let buf = dec.finish().unwrap();
    assert_eq!(buf, data);

    let mut enc2 = Encoder::new(Vec::new(), 3).unwrap();
    enc2.long_distance_matching(false);
    enc2.write_all(&data).unwrap();
    enc2.flush().unwrap();
    let out2 = enc2.get_ref().clone();
    let mut dec2 = Decoder::with_writer(Vec::new());
    dec2.write_all(&out2).unwrap();
    let buf2 = dec2.finish().unwrap();
    assert_eq!(buf2, data);
}

#[test]
fn decoder_set_parameter_window_log_max_ok() {
    let mut dec = Decoder::with_writer(Vec::new());
    dec.set_parameter(DParameter::WindowLogMax(12)).unwrap();
    dec.set_parameter(DParameter::WindowLogMax(0)).unwrap();
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decoder_default_window_log_max_is_27() {
    // No set_parameter: stream default bound is 27, so a 1<<28 window
    // frame must fail at flush, while a 1<<27 window frame decodes.
    let mut out = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out);
        dec.write_all(&window_frame(1 << 28)).unwrap();
        assert_matches!(
            dec.flush(),
            Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
        );
    }
    let mut out2 = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out2);
        dec.write_all(&window_frame(1 << 27)).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(out2, b"hello world");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decoder_set_parameter_window_log_max_zero_maps_to_27() {
    let mut out = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out);
        dec.set_parameter(DParameter::WindowLogMax(0)).unwrap();
        dec.write_all(&window_frame(1 << 28)).unwrap();
        assert_matches!(
            dec.flush(),
            Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
        );
    }
    let mut out2 = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out2);
        dec.set_parameter(DParameter::WindowLogMax(28)).unwrap();
        dec.write_all(&window_frame(1 << 28)).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(out2, b"hello world");
}

#[test]
fn decoder_set_parameter_window_log_max_rejects_too_large() {
    let mut dec = Decoder::with_writer(Vec::new());
    let err = dec.set_parameter(DParameter::WindowLogMax(32)).unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: invalid window log max");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decoder_set_parameter_round_trip_with_window_log_max() {
    use std::io::Write;
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let buf = encode_frame(&data);
    let mut out = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out);
        dec.set_parameter(DParameter::WindowLogMax(17)).unwrap();
        dec.write_all(&buf).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(out, data);

    // A bound smaller than the frame's window log must fail at flush.
    let mut out2 = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out2);
        dec.set_parameter(DParameter::WindowLogMax(12)).unwrap();
        dec.write_all(&buf).unwrap();
        assert_matches!(
            dec.flush(),
            Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
        );
    }
}

#[test]
fn encoder_new_ok() {
    let enc = Encoder::new(Vec::new(), 3).unwrap();
    let _ = enc.get_ref();
}

#[test]
fn encoder_with_dictionary_round_trip_smoke() {
    use crate::bulk::Decompressor;
    use std::io::Write;
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    let mut d = Decompressor::with_dictionary(dict).unwrap();
    let out = d.decompress(&buf, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_with_prepared_dictionary_round_trip_smoke() {
    use crate::bulk::Decompressor;
    use crate::dict::{DecoderDictionary, EncoderDictionary};
    use std::io::Write;
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let dec_dict = DecoderDictionary::try_copy(&bytes).unwrap();
    let data = b"some full-dictionary content shared by the data";
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
    let out = d.decompress(&buf, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_auto_finish_with_dict_smoke() {
    use crate::bulk::Decompressor;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let called = Arc::new(Mutex::new(None::<bool>));
    let called2 = called.clone();
    let mut buf = Vec::new();
    let enc = Encoder::with_dictionary(&mut buf, 3, dict).unwrap();
    let mut wrapper = enc.on_finish(move |result| {
        *called2.lock().unwrap() = Some(result.is_ok());
    });
    wrapper.write_all(data).unwrap();
    drop(wrapper);
    assert_eq!(*called.lock().unwrap(), Some(true));
    let mut d = Decompressor::with_dictionary(dict).unwrap();
    let out = d.decompress(&buf, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_with_prefix_ok() {
    let enc = Encoder::with_prefix(Vec::new(), 3, Vec::new()).unwrap();
    let _ = enc.get_ref();
}

#[test]
fn encoder_with_ref_prefix_ok() {
    let prefix = b"prefix".to_vec();
    let enc = Encoder::with_ref_prefix(Vec::new(), 3, &prefix).unwrap();
    let _ = enc.get_ref();
}

#[test]
fn encoder_with_writer_ok() {
    let mut buf = Vec::new();
    let enc = Encoder::with_writer(&mut buf);
    let _ = enc.get_ref();
}

#[test]
fn encoder_get_mut_returns_underlying_writer() {
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.get_mut().push(0x01);
    drop(enc);
    assert_eq!(buf, vec![0x01]);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_finish_round_trip() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read, Write};
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(&data).unwrap();
        let r = enc.finish();
        assert_matches!(r, Ok(_));
    }
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_try_finish_returns_writer_and_ok() {
    use std::io::Write;
    let data = b"hello try_finish".to_vec();
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.write_all(&data).unwrap();
    let writer = enc.try_finish().map_err(|e| e.into_parts().1).unwrap();
    assert_eq!(writer.len(), buf.len());
}

#[test]
fn encoder_do_finish_ok_and_writes_frame() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read, Write};
    let data = b"do_finish".to_vec();
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.write_all(&data).unwrap();
    assert_matches!(enc.do_finish(), Ok(()));
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_write_after_finish_errors() {
    use std::io::Write;
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.write_all(b"x").unwrap();
    enc.finish().unwrap();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.write_all(b"y").unwrap();
    enc.do_finish().unwrap();
    let err = enc.write(b"z").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn decoder_with_dictionary_and_prepared_dictionary_ok() {
    use crate::dict::DecoderDictionary;
    let mut raw_buf = Vec::new();
    let dec = Decoder::with_dictionary(&mut raw_buf, b"raw prefix").unwrap();
    let _ = dec.get_ref();
    let bytes = crate::dict::valid_full_dict(
        0xCAFE_BABE,
        b"some full-dictionary content shared by the data",
    );
    let dict = DecoderDictionary::try_copy(&bytes).unwrap();
    let mut prep_buf = Vec::new();
    let dec = Decoder::with_prepared_dictionary(&mut prep_buf, &dict);
    let _ = dec.get_ref();
}

#[test]
fn auto_finish_encoder_drop_invokes_callback_with_ok() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    let called = Arc::new(Mutex::new(None::<bool>));
    let called2 = called.clone();
    let mut buf = Vec::new();
    let enc = Encoder::new(&mut buf, 3).unwrap();
    let wrapper = enc.on_finish(move |result| {
        *called2.lock().unwrap() = Some(result.is_ok());
    });
    // write some data through the wrapper, then drop should finish the stream
    let mut wrapper = wrapper;
    wrapper.write_all(&vec![0xAA; 1000]).unwrap();
    drop(wrapper);
    assert_eq!(*called.lock().unwrap(), Some(true));
}

#[test]
fn auto_flush_decoder_drop_invokes_callback() {
    use std::sync::{Arc, Mutex};
    let called = Arc::new(Mutex::new(false));
    let called2 = called.clone();
    let mut buf = Vec::new();
    let dec = Decoder::with_writer(&mut buf);
    let wrapper = dec.on_flush(move |_| *called2.lock().unwrap() = true);
    drop(wrapper);
    assert!(*called.lock().unwrap());
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_write_flush_round_trip() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let buf = encode_frame(&data);
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_include_checksum_roundtrip() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read, Write};
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.include_checksum(true);
        // large enough to not be single-segment
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_include_magicbytes_omits_magic() {
    let data = b"hello world".to_vec();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.include_magicbytes(false);
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    assert!(!buf.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
}

#[test]
fn encoder_include_checksum_default_roundtrip_has_no_checksum() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let data = b"checksum-free".to_vec();
    let buf = encode_frame(&data);
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_window_log_caps_window() {
    use std::io::Write;
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.window_log(Some(NonZeroU8::new(12).unwrap()));
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    // magic (4) + descriptor (1) + window (1, multi-segment) + content size
    assert!(buf.len() > 4 + 1 + 1 + 4);
}

#[test]
fn encoder_set_pledged_src_size_stored_and_roundtrip() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read, Write};
    let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_pledged_src_size(Some(data.len() as u64));
        enc.include_contentsize(true);
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_include_contentsize_false_omits_contentsize_field() {
    use std::io::Write;
    // Use a multi-segment frame by exceeding the window (window_log small).
    let data: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.window_log(Some(NonZeroU8::new(11).unwrap())); // 2048-byte window, multi-segment
        enc.include_contentsize(false);
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
    assert!(!header.single_segment);
    assert_eq!(header.content_size, None);
}

#[test]
fn encoder_with_dictionary_level_preserved_smoke() {
    use crate::bulk::Decompressor;
    use std::io::Write;
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_dictionary(&mut buf, 1, dict).unwrap();
        enc.write_all(data).unwrap();
        enc.finish().unwrap();
    }
    let mut d = Decompressor::with_dictionary(dict).unwrap();
    let out = d.decompress(&buf, data.len()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_supported_setters_ok() {
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.include_checksum(true);
    enc.include_contentsize(true);
    enc.window_log(Some(NonZeroU8::new(10).unwrap()));
    enc.include_magicbytes(true);
    enc.set_pledged_src_size(Some(100));
    enc.set_pledged_src_size(None);
}

#[test]
fn encoder_recommended_input_size_nonzero() {
    assert!(Encoder::<io::Cursor<Vec<u8>>>::recommended_input_size() > 0);
}

// --- ported reference stream-encoder tests (zstd-rs/src/stream/write/tests.rs
// and zstd-rs/src/stream/tests.rs) ---

use partial_io::{PartialOp, PartialWrite};
use std::io::{self, Write};
use std::iter;

use crate::stream::functions::decode_all;

fn setup_partial_write(input: &[u8]) -> Encoder<'_, PartialWrite<Vec<u8>>> {
    let buf = PartialWrite::new(Vec::new(), iter::repeat(PartialOp::Limited(1)));
    let mut z = Encoder::new(buf, 1).unwrap();
    z.write_all(input).unwrap();
    z
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_partial_write_flush() {
    let input = vec![b'b'; 128 * 1024];
    let mut z = setup_partial_write(&input);
    z.flush().unwrap();
    let buf = z.finish().unwrap().into_inner();
    assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_partial_write_finish() {
    let input = vec![b'b'; 128 * 1024];
    let z = setup_partial_write(&input);
    let buf = z.finish().unwrap().into_inner();
    assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
}

#[test]
fn encoder_try_finish_resumes_after_failed_write() {
    let mut z = setup_try_finish();
    z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
    z.flush().unwrap();
    let buf = match z.try_finish() {
        Ok(buf) => buf.into_inner(),
        Err(e) => panic!("try_finish failed with {e:?}"),
    };
    assert_eq!(&decode_all(&buf[..]).unwrap(), b"hello");
}

fn setup_try_finish() -> Encoder<'static, PartialWrite<Vec<u8>>> {
    let buf = PartialWrite::new(Vec::new(), iter::repeat(PartialOp::Unlimited));
    let mut z = Encoder::new(buf, 19).unwrap();
    z.write_all(b"hello").unwrap();
    z.get_mut()
        .set_ops(iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)));
    let fe = z.try_finish().unwrap_err();
    let (z, err) = fe.into_parts();
    assert_matches!(
        err,
        Error::Io(ref e) if e.kind() == io::ErrorKind::WouldBlock
            && e.to_string() == "error during write, generated by partial-io"
    );
    z
}

#[test]
fn encoder_write_after_try_finish_errors() {
    let mut z = setup_try_finish();
    // Reference zstd-rs panics here; rustdz reports a write error instead.
    assert_matches!(
        z.write_all(b"hello world"),
        Err(e) if e.kind() == io::ErrorKind::Other && e.to_string() == "encoder is finished"
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_failing_write_does_not_corrupt_stream() {
    let buf = PartialWrite::new(
        Vec::new(),
        iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)),
    );
    let mut z = Encoder::new(buf, 1).unwrap();
    let input = vec![b'b'; 128 * 1024];
    assert_eq!(z.write(&input).unwrap(), 128 * 1024);
    // rustdz does not flush internally during write, so the writing that
    // would fail in zstd-rs is not flagged at this point; the failure
    // surfaces at finish time instead.
    assert_eq!(z.get_ref().get_ref(), &Vec::<u8>::new());
    z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
    let buf = z.finish().unwrap().into_inner();
    assert_eq!(&decode_all(&buf[..]).unwrap(), &input);
}

#[test]
fn encoder_finish_then_write_errors_unsupported() {
    let input = b"finish empty encoder";
    let mut z = Encoder::new(Vec::new(), 1).unwrap();
    z.write_all(input).unwrap();
    z.do_finish().unwrap();
    assert_eq!(
        z.write(b"x").unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn encoder_empty_do_finish_produces_empty_frame() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.do_finish().unwrap();
    let buf = enc.get_ref();
    assert_ne!(*buf, Vec::<u8>::new(), "empty finish must emit a frame");
    assert_eq!(decode_all(&buf[..]).unwrap(), b"");
}

#[test]
fn encoder_empty_finish_produces_empty_frame() {
    let enc = Encoder::new(Vec::new(), 3).unwrap();
    let buf = enc.finish().unwrap();
    assert_ne!(buf, Vec::<u8>::new(), "empty finish must emit a frame");
    assert_eq!(decode_all(&buf[..]).unwrap(), b"");
}

#[test]
fn encoder_empty_try_finish_produces_empty_frame() {
    let enc = Encoder::new(Vec::new(), 3).unwrap();
    let buf = enc.try_finish().map_err(|_| ()).unwrap();
    assert_ne!(buf, Vec::<u8>::new(), "empty try_finish must emit a frame");
    assert_eq!(decode_all(&buf[..]).unwrap(), b"");
}

#[test]
fn encoder_empty_auto_finish_produces_empty_frame() {
    let mut output = Vec::new();
    {
        let _enc = Encoder::new(&mut output, 3).unwrap().auto_finish();
    }
    assert_ne!(
        output,
        Vec::<u8>::new(),
        "empty auto-finish must emit a frame"
    );
    assert_eq!(decode_all(&output[..]).unwrap(), b"");
}

#[test]
fn encoder_finish_empty_encoder() {
    let mut enc = Encoder::new(Vec::new(), 0).unwrap();
    enc.do_finish().unwrap();
    enc.write_all(b"this should not work").unwrap_err();
    enc.finish().unwrap();
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_set_target_cblock_size_roundtrip() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let buf = Vec::new();
    let mut enc = Encoder::new(buf, 3).unwrap();
    enc.set_target_cblock_size(NonZeroU32::new(1024));
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let buf = enc.finish().unwrap();
    let s = decode_all(&buf[..]).unwrap();
    assert_eq!(s, data);

    // set_parameter with TargetCBlockSize is accepted.
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::TargetCBlockSize(1024))
        .unwrap();
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let buf = enc.finish().unwrap();
    let s = decode_all(&buf[..]).unwrap();
    assert_eq!(s, data);

    // Removing the constraint is accepted.
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_target_cblock_size(None);
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
}

#[test]
fn encoder_flush_then_finish_round_trip() {
    let buf = Vec::new();
    let mut z = Encoder::new(buf, 19).unwrap();
    z.write_all(b"hello").unwrap();
    z.flush().unwrap();
    let buf = z.finish().unwrap();
    let s = decode_all(&buf[..]).unwrap();
    assert_eq!(s, b"hello");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_auto_finish_panicking_writer_does_not_use_writer_after_panic() {
    struct Panicking;
    impl Write for Panicking {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("this writer panics");
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let input = vec![b'b'; 128 * 1024];
    std::panic::catch_unwind(|| {
        let mut encoder = Encoder::new(Panicking, 1).unwrap().auto_finish();
        encoder.write_all(&input).and_then(|()| encoder.flush())
    })
    .unwrap_err();
}

#[test]
fn encoder_auto_finish_panic_while_unwinding_still_finishes_frame() {
    let mut output = Vec::new();
    let input = b"Abcdefghabcdefgh";
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut encoder = Encoder::new(&mut output, 1).unwrap().auto_finish();
        encoder.write_all(input).unwrap();
        panic!("something else panics");
    }))
    .unwrap_err();
    assert_eq!(&decode_all(&output[..]).unwrap(), input);
}

#[cfg_attr(miri, ignore = "panic-during-unwind path trips miri leak check")]
#[test]
fn encoder_auto_finish_callback_panic_is_discarded_during_unwind() {
    std::panic::catch_unwind(|| {
        let _encoder = Encoder::new(Vec::new(), 1)
            .unwrap()
            .on_finish(|_| panic!("this callback panics"));
        panic!("something else panics");
    })
    .unwrap_err();
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_flush_between_finish_attempts() {
    let mut seed = 1u32;
    let input: Vec<u8> = (0..100_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            u8::try_from((seed >> 16) % 256).unwrap()
        })
        .collect();
    let blocked_encoder = || {
        let ops = [
            PartialOp::Limited(10_000),
            PartialOp::Err(io::ErrorKind::WouldBlock),
            PartialOp::Err(io::ErrorKind::WouldBlock),
        ];
        let buf = PartialWrite::new(Vec::new(), ops);
        let mut encoder = Encoder::new(buf, 1).unwrap();
        encoder.write_all(&input).unwrap();
        assert_matches!(
            encoder.do_finish(),
            Err(Error::Io(ref e)) if e.kind() == io::ErrorKind::WouldBlock
                && e.to_string() == "error during write, generated by partial-io"
        );
        encoder
    };

    let mut encoder = blocked_encoder();
    assert_eq!(
        encoder.flush().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    encoder.flush().unwrap();
    encoder.do_finish().unwrap();
    let buf = encoder.get_ref().get_ref();
    assert_eq!(&decode_all(&buf[..]).unwrap(), &input);

    let mut encoder = blocked_encoder();
    assert_eq!(
        encoder.write(b"more").unwrap_err().kind(),
        io::ErrorKind::Other
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decoder_write_flush_decompresses() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let frame = crate::bulk::compress(&data, 3).unwrap();
    let mut out = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out);
        dec.write_all(&frame).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(out, data);
}

#[test]
fn decoder_finish_returns_writer_and_round_trips() {
    let data = b"hello decoder finish".to_vec();
    let frame = crate::bulk::compress(&data, 3).unwrap();
    let mut out = Vec::new();
    let mut dec = Decoder::new(&mut out);
    dec.write_all(&frame).unwrap();
    let _ = dec.finish().unwrap();
    assert_eq!(out, data);
}

#[test]
fn decoder_write_after_finish_errors() {
    let frame = crate::bulk::compress(b"hello", 3).unwrap();
    let mut dec = Decoder::new(Vec::new());
    dec.write_all(&frame).unwrap();
    dec.do_finish().unwrap();
    assert_matches!(
        dec.write(b"x"),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput && e.to_string() == "invalid state"
    );
}

#[test]
fn decoder_empty_do_finish_ok() {
    let mut dec = Decoder::new(Vec::new());
    assert_matches!(dec.do_finish(), Ok(()));
}

#[test]
fn decoder_with_dictionary_round_trip() {
    let dict = b"some dictionary context that appears in the data too";
    let data = b"some dictionary context that appears in the data too";
    let frame = encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: None,
            dictionary: Some(DictState::Raw(Cow::Owned(dict.to_vec()))),
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            ..Default::default()
        },
        NeverCancelled,
    )
    .unwrap();
    let mut out = Vec::new();
    let mut dec = Decoder::with_dictionary(&mut out, dict).unwrap();
    dec.write_all(&frame).unwrap();
    dec.finish().unwrap();
    assert_eq!(out, data);
}

#[test]
fn decoder_max_block_size_rejects_block_over_cap_and_accepts_capped() {
    use crate::test_util::repeating_text_data;
    use std::io::{self, Write};
    let data = repeating_text_data(5_000);
    let capped_frame = encode_frame_with_parameter(&data, CParameter::MaxBlockSize(1024));
    let default_frame = encode_frame(&data);

    let mut out = Vec::new();
    let mut dec = Decoder::new(&mut out);
    dec.set_parameter(DParameter::MaxBlockSize(1024)).unwrap();
    dec.write_all(&capped_frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, data);

    let mut out2 = Vec::new();
    let mut dec2 = Decoder::new(&mut out2);
    dec2.set_parameter(DParameter::MaxBlockSize(1024)).unwrap();
    dec2.write_all(&default_frame).unwrap();
    assert_matches!(
        dec2.flush(),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn read_decoder_max_block_size_rejects_block_over_cap() {
    use crate::stream::read::Decoder as ReadDecoder;
    use crate::test_util::repeating_text_data;
    use std::io::Read;
    let data = repeating_text_data(5_000);
    let default_frame = encode_frame(&data);
    let mut dec = ReadDecoder::new(io::Cursor::new(default_frame));
    dec.set_parameter(DParameter::MaxBlockSize(1024)).unwrap();
    let mut out = Vec::new();
    assert_matches!(
        dec.read_to_end(&mut out),
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn decoder_recommended_input_size_nonzero() {
    assert!(Decoder::<io::Cursor<Vec<u8>>>::recommended_input_size() > 0);
}

#[test]
fn encoder_set_pledged_src_size_mismatch_errors_at_flush() {
    use std::io::Write;
    let data = b"hello pledged".to_vec();
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.set_pledged_src_size(Some(999));
    enc.write_all(&data).unwrap();
    assert_matches!(
        enc.flush(),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput
            && e.to_string() == "invalid argument: pledged size does not match actual input size"
    );

    let mut buf2 = Vec::new();
    let mut enc = Encoder::new(&mut buf2, 3).unwrap();
    enc.set_pledged_src_size(Some(data.len() as u64));
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
}

#[test]
fn encoder_include_dictid_false_omits_header_dict_id() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
        enc.include_dictid(false);
        enc.write_all(b"hello").unwrap();
        enc.flush().unwrap();
    }
    let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
    assert!(header.dict_id.is_none());
}

#[test]
fn encoder_include_dictid_true_preserves_header_dict_id() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
        enc.write_all(b"hello").unwrap();
        enc.flush().unwrap();
    }
    let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
    assert_eq!(header.dict_id, NonZeroU32::new(0x1234_5678));
}

#[test]
fn encoder_set_parameter_dict_id_flag() {
    let bytes = crate::dict::valid_full_dict(
        0x1234_5678,
        b"some full-dictionary content shared by the data",
    );
    let enc_dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
    let mut buf = Vec::new();
    let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
    enc.set_parameter(CParameter::DictIdFlag(false)).unwrap();
    enc.write_all(b"hello").unwrap();
    enc.flush().unwrap();
    let (header, _rest) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
    assert!(header.dict_id.is_none());
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn decoder_set_pledged_src_size_validated_at_flush() {
    use std::io::Write;
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let frame = crate::bulk::compress(&data, 3).unwrap();

    // Matching pledged size round-trips.
    let mut out = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out);
        dec.set_pledged_src_size(Some(data.len() as u64));
        dec.write_all(&frame).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(out, data);

    // Mismatching pledged size errors at flush.
    let mut out2 = Vec::new();
    {
        let mut dec = Decoder::with_writer(&mut out2);
        dec.set_pledged_src_size(Some(999));
        dec.write_all(&frame).unwrap();
        assert_matches!(
            dec.flush(),
            Err(e) if e.kind() == io::ErrorKind::InvalidInput
                && e.to_string() == "invalid argument: pledged size does not match decompressed size"
        );
    }
}

#[test]
fn decoder_include_magicbytes_roundtrip() {
    let data = b"stream magicless".to_vec();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 3).unwrap();
    enc.include_magicbytes(false);
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.include_magicbytes(false);
    dec.write_all(&out).unwrap();
    let out2 = dec.finish().unwrap();
    assert_eq!(out2, data);
}

#[test]
fn decoder_include_magicbytes_true_rejects_magicless() {
    let data = b"stream magicless".to_vec();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 3).unwrap();
    enc.include_magicbytes(false);
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.include_magicbytes(true);
    dec.write_all(&out).unwrap();
    assert_matches!(
        dec.finish(),
        Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid frame header"
    );
}

#[test]
fn decoder_include_magicbytes_false_rejects_magic_bearing() {
    let data = b"stream plain".to_vec();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 3).unwrap();
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.include_magicbytes(false);
    dec.write_all(&out).unwrap();
    assert_matches!(
        dec.finish(),
        Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid frame header"
    );
}

#[test]
fn decoder_default_accepts_magicless() {
    let data = b"stream magicless".to_vec();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 3).unwrap();
    enc.include_magicbytes(false);
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.write_all(&out).unwrap();
    let out2 = dec.finish().unwrap();
    assert_eq!(out2, data);
}

#[test]
fn decoder_set_parameter_format_magicless_applied() {
    let data = b"stream magicless".to_vec();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 3).unwrap();
    enc.include_magicbytes(false);
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let mut dec = Decoder::with_writer(Vec::new());
    dec.set_parameter(DParameter::Format(FrameFormat::Magicless))
        .unwrap();
    dec.write_all(&out).unwrap();
    let out2 = dec.finish().unwrap();
    assert_eq!(out2, data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_multithread_small_writes_produce_single_frame() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.multithread(Some(1));
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 253) as u8).collect();
    for chunk in data.chunks(10 * 1024) {
        enc.write_all(chunk).unwrap();
    }
    let buf = enc.finish().unwrap();
    // One frame: the whole buffer parses as a single header-carrying frame.
    let (header, _) = crate::format::header::parse::parse_header(&buf[4..]).unwrap();
    assert_eq!(header.content_size, Some(data.len() as u64));
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_multithread_empty_input_produces_empty_frame() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.multithread(Some(1));
    let buf = enc.finish().unwrap();
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, []);
}

#[test]
fn encoder_multithread_flush_emits_frame_per_flush() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.multithread(Some(1));
        enc.write_all(b"first").unwrap();
        enc.flush().unwrap();
        enc.write_all(b"second").unwrap();
        enc.flush().unwrap();
    }
    let r = &buf[4..];
    let (h1, _) = crate::format::header::parse::parse_header(r).unwrap();
    assert_eq!(h1.content_size, Some(5));
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"firstsecond");
}

#[cfg(feature = "parallel")]
#[test]
fn encoder_multithread_second_frame_advances_mt_salt_pool() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 600_000 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(600_000);
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 5).unwrap();
    enc.set_parameter(CParameter::WindowLog(17)).unwrap();
    enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::Greedy))
        .unwrap();
    enc.multithread(Some(1));
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let first_frame = (**enc.get_ref()).clone();
    let pool_after_first = mt_salt_pool_states(&enc);
    assert_ne!(pool_after_first, []);
    for (salt, entropy) in &pool_after_first {
        assert_eq!(*salt, FIRST_HASH_SALT);
        assert_ne!(*entropy, 0);
    }
    enc.write_all(&data).unwrap();
    enc.do_finish().unwrap();
    let pool_after_second = mt_salt_pool_states(&enc);
    assert_eq!(pool_after_second.len(), pool_after_first.len());
    for ((salt, entropy), (first_salt, first_entropy)) in
        pool_after_second.iter().zip(&pool_after_first)
    {
        assert_eq!(*first_salt, FIRST_HASH_SALT);
        assert_eq!(*salt, advance_hash_salt(FIRST_HASH_SALT, *first_entropy));
        assert_ne!(*entropy, *first_entropy);
    }
    drop(enc);
    let mut fresh = Encoder::new(Vec::new(), 5).unwrap();
    fresh.set_parameter(CParameter::WindowLog(17)).unwrap();
    fresh
        .set_parameter(CParameter::Strategy(crate::parameters::Strategy::Greedy))
        .unwrap();
    fresh.multithread(Some(1));
    fresh.write_all(&data).unwrap();
    let fresh_first = fresh.finish().unwrap();
    // First frame is byte-identical to a fresh encoder; the second frame's
    // bytes need not differ (this input's matches do not expose the salt),
    // so the pool-state assertions above pin the advancement.
    assert_eq!(first_frame, fresh_first);
    assert_eq!(buf.len(), first_frame.len() + fresh_first.len());
    let mut expected = data.clone();
    expected.extend_from_slice(&data);
    assert_eq!(decode_all(&buf[..]).unwrap(), expected);
}

#[cfg(feature = "parallel")]
#[test]
fn encoder_multithread_second_small_frame_advances_mt_workspace_row_hash_salt() {
    use crate::compress::strategy::row::{FIRST_HASH_SALT, advance_hash_salt};
    let mut data = Vec::new();
    while data.len() < 65536 {
        data.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data.truncate(65536);
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 5).unwrap();
    enc.set_parameter(CParameter::WindowLog(17)).unwrap();
    enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::Greedy))
        .unwrap();
    enc.multithread(Some(1));
    enc.write_all(&data).unwrap();
    enc.flush().unwrap();
    let first_frame = (**enc.get_ref()).clone();
    let (salt_after_first, entropy_after_first) = mt_workspace_state(&enc);
    assert_eq!(salt_after_first, FIRST_HASH_SALT);
    assert_ne!(entropy_after_first, 0);
    enc.write_all(&data).unwrap();
    enc.do_finish().unwrap();
    let (salt_after_second, entropy_after_second) = mt_workspace_state(&enc);
    assert_eq!(
        salt_after_second,
        advance_hash_salt(FIRST_HASH_SALT, entropy_after_first)
    );
    assert_ne!(entropy_after_second, entropy_after_first);
    drop(enc);
    let mut fresh = Encoder::new(Vec::new(), 5).unwrap();
    fresh.set_parameter(CParameter::WindowLog(17)).unwrap();
    fresh
        .set_parameter(CParameter::Strategy(crate::parameters::Strategy::Greedy))
        .unwrap();
    fresh.multithread(Some(1));
    fresh.write_all(&data).unwrap();
    let fresh_first = fresh.finish().unwrap();
    // A fresh encoder starts from the zeroed workspace, so its first frame
    // is byte-identical to `first_frame`; the salt progression above (not a
    // byte difference, which this input's matches do not expose) pins that
    // the second frame was encoded from the advanced workspace state.
    assert_eq!(first_frame, fresh_first);
    let mut expected = data.clone();
    expected.extend_from_slice(&data);
    assert_eq!(decode_all(&buf[..]).unwrap(), expected);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn encoder_multithread_tier3_roundtrips() {
    use crate::stream::read::Decoder as ReadDecoder;
    use std::io::{self, Read};
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.multithread(Some(0));
    let data: Vec<u8> = (0..120_000u32).map(|i| (i % 249) as u8).collect();
    for chunk in data.chunks(8 * 1024) {
        enc.write_all(chunk).unwrap();
    }
    let buf = enc.finish().unwrap();
    let mut dec = ReadDecoder::new(io::Cursor::new(buf));
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[cfg(feature = "parallel")]
#[test]
fn do_finish_parallel_already_finished_returns_ok() {
    let mut z = Encoder::new(Vec::new(), 3).unwrap();
    z.do_finish().unwrap();
    z.do_finish().unwrap();
}

#[cfg(feature = "parallel")]
#[test]
fn do_finish_parallel_parallel_none_returns_ok_and_marks_finished() {
    let mut z = Encoder::with_writer(Vec::new());
    z.do_finish().unwrap();
    assert!(z.finished);
    assert_ne!(
        *z.get_ref(),
        Vec::<u8>::new(),
        "do_finish without prior write must emit a frame"
    );
    assert_eq!(decode_all(&z.get_ref()[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn flush_parallel_parallel_none_returns_ok() {
    let mut z = Encoder::with_writer(Vec::new());
    z.flush().unwrap();
    assert_ne!(
        *z.get_ref(),
        Vec::<u8>::new(),
        "flush without prior write must emit a frame"
    );
    assert_eq!(decode_all(&z.get_ref()[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn with_writer_finish_without_write_produces_empty_frame() {
    let buf = Encoder::with_writer(Vec::new()).finish().unwrap();
    assert_ne!(
        buf,
        Vec::<u8>::new(),
        "with_writer finish without prior write must emit a frame"
    );
    assert_eq!(decode_all(&buf[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn with_writer_flush_without_write_produces_empty_frame() {
    let mut enc = Encoder::with_writer(Vec::new());
    enc.flush().unwrap();
    assert_ne!(
        *enc.get_ref(),
        Vec::<u8>::new(),
        "with_writer flush without prior write must emit a frame"
    );
    assert_eq!(decode_all(&enc.get_ref()[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn with_writer_do_finish_without_write_produces_empty_frame() {
    let mut enc = Encoder::with_writer(Vec::new());
    enc.do_finish().unwrap();
    assert!(enc.finished);
    assert_ne!(
        *enc.get_ref(),
        Vec::<u8>::new(),
        "with_writer do_finish without prior write must emit a frame"
    );
    assert_eq!(decode_all(&enc.get_ref()[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn with_writer_try_finish_without_write_produces_empty_frame() {
    let buf = Encoder::with_writer(Vec::new())
        .try_finish()
        .map_err(|e| e.into_parts().1)
        .unwrap();
    assert_ne!(
        buf,
        Vec::<u8>::new(),
        "with_writer try_finish without prior write must emit a frame"
    );
    assert_eq!(decode_all(&buf[..]).unwrap(), b"");
}

#[cfg(feature = "parallel")]
#[test]
fn with_writer_flush_without_write_then_write_round_trips() {
    let mut enc = Encoder::with_writer(Vec::new());
    enc.flush().unwrap();
    enc.write_all(b"hello").unwrap();
    let buf = enc.finish().unwrap();
    assert_eq!(decode_all(&buf[..]).unwrap(), b"hello");
}

#[cfg(feature = "parallel")]
#[test]
fn flush_parallel_retry_pending_frame_success() {
    let mut z = setup_try_finish();
    z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
    z.flush().unwrap();
    assert!(parallel_state(&z).is_none_or(|p| p.pending_frame.is_none()));
}

#[cfg(feature = "parallel")]
#[test]
fn flush_parallel_retry_pending_frame_failure_keeps_frame() {
    let mut z = setup_try_finish();
    let err = z.flush().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    let pending = parallel_state(&z).and_then(|p| p.pending_frame.clone());
    assert!(pending.is_some());
}

#[cfg(feature = "parallel")]
#[test]
fn do_finish_parallel_retry_pending_frame_failure_keeps_frame() {
    let mut z = setup_try_finish();
    let err = z.do_finish().unwrap_err();
    assert!(matches!(err, Error::Io(_)));
    let pending = parallel_state(&z).and_then(|p| p.pending_frame.clone());
    assert!(pending.is_some());
}

#[cfg(feature = "parallel")]
#[test]
fn do_finish_parallel_retry_pending_frame_success() {
    let mut z = setup_try_finish();
    z.get_mut().set_ops(iter::repeat(PartialOp::Unlimited));
    z.do_finish().unwrap();
    assert!(z.finished);
}

#[cfg(feature = "parallel")]
#[test]
fn flush_parallel_cancelled_dispatch_restores_buffered_chunk() {
    let mut z = Encoder::with_executor(Vec::new(), Arc::new(SequentialExecutor));
    z.write_all(b"hello").unwrap();
    let state = parallel_state_mut(&mut z).expect("parallel state");
    state.cancel.cancel();
    let err = z.flush().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    let state = parallel_state(&z).expect("parallel state");
    assert_eq!(state.buffered, b"hello");
}

#[cfg(feature = "parallel")]
#[test]
fn flush_parallel_mid_frame_write_error_keeps_chunk_unrestored() {
    let buf = PartialWrite::new(
        Vec::new(),
        iter::once(PartialOp::Limited(1))
            .chain(iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock))),
    );
    let mut z = Encoder::with_executor(buf, Arc::new(SequentialExecutor));
    z.write_all(b"hello").unwrap();
    let err = z.flush().unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    let state = parallel_state(&z).expect("parallel state");
    assert_eq!(state.buffered, []);
    let pending = state.pending_frame.as_ref().expect("pending frame");
    assert_eq!(pending.1, 1);
}

#[test]
#[cfg(not(feature = "parallel"))]
fn encoder_retains_buffers_across_flushes() {
    let data = vec![7u8; 100_000];
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        let (cap1, blocks_cap) = match &enc.mode {
            Mode::Single {
                pending, blocks, ..
            } => (pending.capacity(), blocks.capacity()),
        };
        assert!(cap1 > 0);
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
        assert!(match &enc.mode {
            Mode::Single { pending, .. } => pending.capacity() >= cap1,
        });
        assert!(match &enc.mode {
            Mode::Single { blocks, .. } => blocks.capacity() >= blocks_cap,
        });
    }
    let mut out = Vec::new();
    {
        let mut dec = Decoder::new(&mut out);
        dec.write_all(&buf).unwrap();
        dec.flush().unwrap();
    }
    assert_eq!(
        out,
        data.clone().into_iter().chain(data).collect::<Vec<u8>>()
    );
}

#[test]
fn decoder_retains_out_buffer_across_flushes() {
    let frame1 = encode_frame(b"first frame payload");
    let frame2 = encode_frame(b"second frame payload");
    let mut buf: Vec<u8> = Vec::new();
    {
        let mut dec = Decoder::new(&mut buf);
        dec.write_all(&frame1).unwrap();
        dec.flush().unwrap();
        let cap1 = dec.out.capacity();
        dec.write_all(&frame2).unwrap();
        dec.flush().unwrap();
        assert!(cap1 > 0);
        assert!(dec.out.capacity() >= cap1);
    }
    assert_eq!(buf, b"first frame payloadsecond frame payload");
}

#[test]
fn encoder_set_parameter_hash_log_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::HashLog(0)).unwrap();
    enc.set_parameter(CParameter::HashLog(6)).unwrap();
    enc.set_parameter(CParameter::HashLog(30)).unwrap();
    let err = enc.set_parameter(CParameter::HashLog(5)).unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: param out of bounds");
    assert_matches!(
        enc.set_parameter(CParameter::HashLog(31)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_chain_log_bounds() {
    let max = if cfg!(target_pointer_width = "64") {
        30
    } else {
        29
    };
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::ChainLog(0)).unwrap();
    enc.set_parameter(CParameter::ChainLog(6)).unwrap();
    enc.set_parameter(CParameter::ChainLog(max)).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::ChainLog(5)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        enc.set_parameter(CParameter::ChainLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_search_log_bounds() {
    let max = if cfg!(target_pointer_width = "64") {
        30
    } else {
        29
    };
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::SearchLog(0)).unwrap();
    enc.set_parameter(CParameter::SearchLog(1)).unwrap();
    enc.set_parameter(CParameter::SearchLog(max)).unwrap();
    assert_matches!(enc.set_parameter(CParameter::SearchLog(0)), Ok(()));
    assert_matches!(
        enc.set_parameter(CParameter::SearchLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_min_match_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::MinMatch(0)).unwrap();
    enc.set_parameter(CParameter::MinMatch(3)).unwrap();
    enc.set_parameter(CParameter::MinMatch(7)).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::MinMatch(2)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        enc.set_parameter(CParameter::MinMatch(8)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_target_length_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::TargetLength(0)).unwrap();
    enc.set_parameter(CParameter::TargetLength(131_072))
        .unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::TargetLength(131_073)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_ldm_hash_log_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::LdmHashLog(0)).unwrap();
    enc.set_parameter(CParameter::LdmHashLog(6)).unwrap();
    enc.set_parameter(CParameter::LdmHashLog(30)).unwrap();
    let err = enc.set_parameter(CParameter::LdmHashLog(5)).unwrap_err();
    assert_eq!(err.to_string(), "invalid argument: param out of bounds");
    assert_matches!(
        enc.set_parameter(CParameter::LdmHashLog(31)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_ldm_min_match_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::LdmMinMatch(0)).unwrap();
    enc.set_parameter(CParameter::LdmMinMatch(4)).unwrap();
    enc.set_parameter(CParameter::LdmMinMatch(4096)).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::LdmMinMatch(3)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    assert_matches!(
        enc.set_parameter(CParameter::LdmMinMatch(4097)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_ldm_bucket_size_log_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::LdmBucketSizeLog(0)).unwrap();
    enc.set_parameter(CParameter::LdmBucketSizeLog(1)).unwrap();
    enc.set_parameter(CParameter::LdmBucketSizeLog(8)).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::LdmBucketSizeLog(9)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_ldm_hash_rate_log_bounds() {
    let max = if cfg!(target_pointer_width = "64") {
        25
    } else {
        24
    };
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    enc.set_parameter(CParameter::LdmHashRateLog(0)).unwrap();
    enc.set_parameter(CParameter::LdmHashRateLog(max)).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::LdmHashRateLog(max + 1)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
}

#[test]
fn encoder_set_parameter_ldm_roundtrip_deterministic() {
    use std::io::{Cursor, Read};
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 97) as u8).collect();
    let mut frame1 = Vec::new();
    let mut frame2 = Vec::new();
    for buf in [&mut frame1, &mut frame2] {
        let mut enc = Encoder::new(buf, 3).unwrap();
        enc.set_parameter(CParameter::Strategy(crate::parameters::Strategy::BtUltra))
            .unwrap();
        enc.set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
        enc.set_parameter(CParameter::LdmHashLog(0)).unwrap();
        enc.set_parameter(CParameter::LdmMinMatch(32)).unwrap();
        enc.set_parameter(CParameter::LdmBucketSizeLog(4)).unwrap();
        enc.set_parameter(CParameter::LdmHashRateLog(8)).unwrap();
        enc.write_all(&data).unwrap();
        enc.finish().unwrap();
    }
    assert_eq!(frame1, frame2);
    let mut out = Vec::new();
    let mut dec = crate::stream::read::Decoder::new(Cursor::new(frame1.as_slice()));
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
}

#[test]
fn encoder_set_parameter_cparams_roundtrip() {
    let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    let mut buf = Vec::new();
    {
        let mut enc = Encoder::new(&mut buf, 3).unwrap();
        enc.set_parameter(CParameter::HashLog(20)).unwrap();
        enc.set_parameter(CParameter::ChainLog(18)).unwrap();
        enc.set_parameter(CParameter::SearchLog(5)).unwrap();
        enc.set_parameter(CParameter::MinMatch(5)).unwrap();
        enc.set_parameter(CParameter::TargetLength(16)).unwrap();
        enc.write_all(&data).unwrap();
        enc.flush().unwrap();
    }
    let s = decode_all(&buf[..]).unwrap();
    assert_eq!(s, data);
}

fn block_sizes(frame: &[u8]) -> Vec<u32> {
    use crate::decompress::block::parse_block_header;
    use crate::format::header::parse::parse_header;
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
    sizes
}

#[test]
fn encoder_set_parameter_max_block_size_bounds() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::MaxBlockSize(512)),
        Err(Error::InvalidArgument(_))
    );
    assert_matches!(enc.set_parameter(CParameter::MaxBlockSize(1024)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::MaxBlockSize(0)), Ok(()));
    assert_matches!(
        enc.set_parameter(CParameter::MaxBlockSize(131_073)),
        Err(Error::InvalidArgument(_))
    );
}

#[test]
fn encoder_set_parameter_max_block_size_caps_blocks() {
    use crate::test_util::repeating_text_data;
    let data = repeating_text_data(5_000);
    let frame = encode_frame_with_parameter(&data, CParameter::MaxBlockSize(1024));
    let sizes = block_sizes(&frame);
    assert!(sizes.len() > 1);
    assert!(sizes.iter().all(|&size| size <= 1024));
    assert_eq!(decode_all(&frame[..]).unwrap(), data);
    // Defaults are unchanged: a frame without MaxBlockSize may use one block.
    let default_frame = encode_frame(&data);
    assert_eq!(decode_all(&default_frame[..]).unwrap(), data);
}

#[test]
fn encoder_set_parameter_src_size_hint_has_no_whole_frame_effect() {
    // Stored only (B.3.2b): the whole-frame path resolves params from
    // `data.len()`, so a hint must not change the frame bytes.
    use crate::test_util::repeating_text_data;
    let data = repeating_text_data(5_000);
    let with_hint = encode_frame_with_parameter(&data, CParameter::SrcSizeHint(1000));
    let without = encode_frame(&data);
    assert_eq!(with_hint, without);
}

#[test]
fn encoder_set_parameter_stable_buffers_accepted_and_stored_only() {
    let mut enc = Encoder::new(Vec::new(), 3).unwrap();
    assert_matches!(enc.set_parameter(CParameter::StableInBuffer(true)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::StableOutBuffer(true)), Ok(()));
    assert_matches!(enc.set_parameter(CParameter::StableInBuffer(false)), Ok(()));
}

#[test]
fn decoder_prepared_dict_first_block_rep_uses_dict_reps() {
    use crate::dict::DecoderDictionary;
    // FUZ-style dict (id 1, reps 4/4/4, content A*16).
    let mut dict_bytes = vec![
        0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4, 0,
        0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
    ];
    dict_bytes.extend_from_slice(&[0x41; 16]);
    let dict = DecoderDictionary::try_new(&dict_bytes).unwrap();
    // Dict reps give XAAAXAAAX; REP_START[0]=1 would give XXXXXXXXX.
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
    frame.extend_from_slice(&[
        0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
    ]);
    let mut out = Vec::new();
    let mut dec = Decoder::with_prepared_dictionary(&mut out, &dict);
    dec.write_all(&frame).unwrap();
    dec.finish().unwrap();
    assert_eq!(out, b"XAAAXAAAX");
}
