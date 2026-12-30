//! Ported upstream `zstreamtest.c` inline scenarios (group 3 of 4.4):
//! `basicUnitTests` / `fuzzerTests` / `fuzzerTests_newAPI`.
//!
//! rustdz has no incremental `compressStream2`/`decompressStream` buffer API,
//! no `stableInBuffer`/`stableOutBuffer`, no `sizeof_*`/`estimate*` context
//! sizes, no `getParameter`, no `compressSequences`/sequence producers, no
//! `maxBlockSize`, no `srcSizeHint`, no trace hooks, no thread-pool/job
//! abandon, and no `DCtx` session-reset semantics. Those scenarios are N-A
//! (grep of `src/` finds none of `stableInBuffer`, `stableOutBuffer`,
//! `sizeof_`, `estimateCStream`, `getParameter`, `compressSequences`,
//! `maxBlockSize`, `srcSizeHint`, `refDDict`, `resetDStream`,
//! `nextSrcSize`, `decompressContinue`). Below, every scenario that is
//! observable through the public bulk / stream `Write`/`Read` API is ported
//! in spirit (same input, same expected round-trip / error), and the N-A
//! items are listed here instead of being faked:
//! stable buffers (normal/too-small/modified/buffered and `compress2`
//! stable in/out, `_c_stableInBuffer` compat with flush/end, context
//! sizes), `maxBlockSize` PR#3418, sequence validation / length overflow /
//! large offset with small window / `offset == windowSize`, external
//! sequence producers, `srcSizeHint` bounds, `refPrefix` dropped/survives
//! reset after a rejected header, abandoning an MT frame with a job in
//! progress, trace hooks, `estimateCStream/DStream`/`sizeof_*` sizes.
//! `decompress byte-by-byte` and `no-progress` are ported only as the
//! observable read/flush chunking of the eager `Decoder`, not as
//! `decompressStream` calls.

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
use std::io::{Read, Write};
use std::num::NonZeroU8;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::{DecoderDictionary, EncoderDictionary};
use zstd::format::header::parse::parse_header;
use zstd::parameters::{CParameter, DParameter, FrameFormat, Strategy};
use zstd::stream::EncoderParamsView;
use zstd::stream::read::Decoder as ReadDecoder;
use zstd::stream::write::{Decoder as WriteDecoder, Encoder};

fn bulk_roundtrip(c: &mut Compressor<'_>, data: &[u8]) -> Vec<u8> {
    let frame = c.compress(data).unwrap();
    Decompressor::default()
        .decompress(&frame, data.len())
        .unwrap()
}

fn decode_read(frame: &[u8]) -> Vec<u8> {
    let mut d = ReadDecoder::new(frame);
    let mut out = Vec::new();
    d.read_to_end(&mut out).unwrap();
    out
}

fn decode_read_bytewise(frame: &[u8]) -> Vec<u8> {
    let mut d = ReadDecoder::new(frame);
    let mut out = Vec::new();
    let mut one = [0u8; 1];
    loop {
        let n = d.read(&mut one).unwrap();
        if n == 0 {
            break;
        }
        out.push(one[0]);
    }
    out
}

fn stream_encode_flush_chunks(chunks: &[&[u8]]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    for chunk in chunks {
        enc.write_all(chunk).unwrap();
        enc.flush().unwrap();
    }
    enc.finish().unwrap();
    buf
}

fn write_decode_chunks(frame: &[u8], chunk: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    for piece in frame.chunks(chunk.max(1)) {
        dec.write_all(piece).unwrap();
    }
    dec.flush().unwrap();
    out
}

fn dict_pattern() -> Vec<u8> {
    (0..4096u32)
        .map(|i| u8::try_from((i * 7 + 3) % 256).unwrap_or_default())
        .collect()
}

fn trained_dict() -> Vec<u8> {
    let samples = datagen::train_samples(4, 2048);
    zstd::dict::from_samples(&samples, 4096).unwrap()
}

// ---------------------------------------------------------------------------
// SEQ_roundTrip / SEQ_generateRoundTrip (spirit): generate chunks targeting
// match length, literal length and offset, round-trip each through a
// streaming encoder (flush per chunk), then decode the concatenation.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqKind {
    Ml,
    Ll,
    Of,
}

struct SeqGen {
    rng: datagen::SplitMix64,
    history: Vec<u8>,
}

impl SeqGen {
    fn new(seed: u64) -> Self {
        Self {
            rng: datagen::SplitMix64::new(seed),
            history: Vec::new(),
        }
    }

    fn generate(&mut self, kind: SeqKind, value: u32) -> Vec<u8> {
        let chunk = match kind {
            SeqKind::Ml => {
                let pattern: Vec<u8> = (0..3).map(|_| (self.rng.next_u64() & 0xFF) as u8).collect();
                let len = usize::try_from(value.clamp(6, 1024)).unwrap_or(6);
                (0..len).map(|i| pattern[i % pattern.len()]).collect()
            }
            SeqKind::Ll => {
                let len = usize::try_from(value.clamp(1, 1024)).unwrap_or(1);
                (0..len)
                    .map(|_| (self.rng.next_u64() & 0xFF) as u8)
                    .collect()
            }
            SeqKind::Of => {
                if self.history.is_empty() {
                    vec![(self.rng.next_u64() & 0xFF) as u8]
                } else {
                    let offset = usize::try_from(
                        value.clamp(1, u32::try_from(self.history.len()).unwrap_or(1)),
                    )
                    .unwrap_or(1)
                    .min(self.history.len());
                    let len = 64usize;
                    (0..len)
                        .map(|i| self.history[self.history.len() - offset + (i % offset)])
                        .collect()
                }
            }
        };
        self.history.extend_from_slice(&chunk);
        chunk
    }
}

#[test]
fn seq_roundtrip_generate_roundtrip_all_kinds() {
    let mut seq_gen = SeqGen::new(0x8765_4321);
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    for value in [0u32, 1, 6, 10, 32, 100, 256, 512] {
        for kind in [SeqKind::Ml, SeqKind::Ll, SeqKind::Of] {
            chunks.push(seq_gen.generate(kind, value));
        }
    }
    let refs: Vec<&[u8]> = chunks.iter().map(Vec::as_slice).collect();
    let frame = stream_encode_flush_chunks(&refs);
    let expected: Vec<u8> = chunks.iter().flatten().copied().collect();
    assert_eq!(decode_read(&frame), expected);
    // Empty SEQ_roundTrip(NULL, 0, e_end): an encoder finished with no input
    // yields an empty frame that decodes to empty.
    let mut buf = Vec::new();
    {
        let enc = Encoder::new(&mut buf, 3).unwrap();
        enc.finish().unwrap();
    }
    assert_ne!(buf, Vec::<u8>::new(), "empty input still emits a frame");
    assert_eq!(decode_read(&buf), Vec::<u8>::new());
}

#[test]
fn seq_roundtrip_with_prepared_dictionary_fse_codes() {
    // Scaled form of the dictionary-FSE test: values < 60, powers of two,
    // and offset values up to (1<<12)-1, windowLog 24, prepared dict.
    let dict = dict_pattern();
    let enc_dict = EncoderDictionary::try_new(&dict, 3).unwrap();
    let dec_dict = DecoderDictionary::try_new(&dict).unwrap();
    let mut seq_gen = SeqGen::new(0x8765_4321);
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    for value in (0..60u32).step_by(7) {
        for kind in [SeqKind::Ml, SeqKind::Ll, SeqKind::Of] {
            chunks.push(seq_gen.generate(kind, value));
        }
    }
    for value in [256u32, 512, 1024, 2048, 4096, 8192, 16384] {
        for kind in [SeqKind::Ml, SeqKind::Ll, SeqKind::Of] {
            chunks.push(seq_gen.generate(kind, value));
            chunks.push(seq_gen.generate(kind, value + (value >> 2)));
        }
    }
    for value in 8..=12u32 {
        chunks.push(seq_gen.generate(SeqKind::Of, (1 << value) - 1));
    }
    let mut buf = Vec::new();
    let mut enc = Encoder::with_prepared_dictionary(&mut buf, &enc_dict).unwrap();
    enc.set_parameter(CParameter::WindowLog(24)).unwrap();
    for chunk in &chunks {
        enc.write_all(chunk).unwrap();
        enc.flush().unwrap();
    }
    enc.finish().unwrap();
    let mut dec = ReadDecoder::with_prepared_dictionary(buf.as_slice(), &dec_dict);
    dec.window_log_max(NonZeroU8::new(24)).unwrap();
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    let expected: Vec<u8> = chunks.iter().flatten().copied().collect();
    assert_eq!(out, expected);
}

// ---------------------------------------------------------------------------
// Bad compression parameters (initCStream_advanced): MinMatch 2, and the
// compressor stays usable after the rejected set.
// ---------------------------------------------------------------------------

#[test]
fn bad_min_match_rejected_and_compressor_usable() {
    let mut c = Compressor::new(1).unwrap();
    assert_matches!(
        c.set_parameter(CParameter::MinMatch(2)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    let data = datagen::mixed_data(0.5, 1024);
    assert_eq!(bulk_roundtrip(&mut c, &data), data);
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 1).unwrap();
    assert_matches!(
        enc.set_parameter(CParameter::MinMatch(2)),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: param out of bounds"
    );
    enc.write_all(&data).unwrap();
    enc.finish().unwrap();
    assert_eq!(decode_read(&buf), data);
}

// ---------------------------------------------------------------------------
// Decompress again without init; early error on incorrect first bytes.
// ---------------------------------------------------------------------------

#[test]
fn decompress_again_without_reinit() {
    let data = datagen::mixed_data(0.5, 8192);
    let frame = Compressor::new(1).unwrap().compress(&data).unwrap();
    let mut d = Decompressor::default();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    // Write-side Decoder: flush, then feed the same frame again (dict
    // persists; input buffer is cleared by flush).
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, [data.as_slice(), data.as_slice()].concat());
}

#[test]
fn early_decompression_error_on_bad_first_bytes() {
    let mut d = Decompressor::default();
    assert_matches!(
        d.decompress(&[0u8; 3], 0),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    assert_matches!(
        d.decompress(&[0xffu8; 5], 0),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    assert_matches!(
        d.decompress(&[0x28, 0xb5, 0x2f, 0xfd, 0x08, 0x00], 0),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
        "reserved header bit"
    );
    // The same decompressor still decodes a good frame afterwards.
    let frame = Compressor::new(1).unwrap().compress(b"hello").unwrap();
    assert_eq!(d.decompress(&frame, 5).unwrap(), b"hello");
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&[0u8; 3]).unwrap();
    assert_matches!(
        dec.flush(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
    let mut r = ReadDecoder::new(&[0u8; 3][..]);
    let mut sink = Vec::new();
    assert_matches!(
        r.read_to_end(&mut sink),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

// ---------------------------------------------------------------------------
// Estimate/check DStream size equivalents: compress_bound bounds the frame,
// decompressed_size / upper_bound / parse_header expose the frame window.
// (sizeof_/estimate* context sizes are N-A.)
// ---------------------------------------------------------------------------

#[test]
fn frame_window_and_bounds_are_checkable() {
    // > 1 << 17 bytes: the window log is not shrunk to the input size
    // (C `ZSTD_adjustCParams` shrinks it for small inputs).
    let data = datagen::mixed_data(0.5, 200_000);
    let mut c = Compressor::new(3).unwrap();
    c.window_log(NonZeroU8::new(17)).unwrap();
    let frame = c.compress(&data).unwrap();
    assert!(frame.len() <= zstd::compress_bound(data.len()).unwrap());
    assert_eq!(zstd::decompressed_size(&frame), Some(data.len() as u64));
    assert_eq!(Decompressor::upper_bound(&frame), Some(data.len()));
    let (header, _) = parse_header(&frame[4..]).unwrap();
    assert_eq!(header.window_size, 1 << 17);
    assert_eq!(header.content_size, Some(data.len() as u64));
    // WindowLogMax(10) rejects this 1<<17 window frame; 17 accepts it.
    let mut d = Decompressor::default();
    d.window_log_max(NonZeroU8::new(10)).unwrap();
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    let mut d2 = Decompressor::default();
    d2.window_log_max(NonZeroU8::new(17)).unwrap();
    assert_eq!(d2.decompress(&frame, data.len()).unwrap(), data);
}

// ---------------------------------------------------------------------------
// Decompress byte-by-byte; no-progress equivalents (truncated / too-small).
// ---------------------------------------------------------------------------

#[test]
fn decompress_byte_by_byte_via_read_api() {
    let payload = datagen::mixed_data(0.5, 4096);
    let frame = Compressor::new(3).unwrap().compress(&payload).unwrap();
    assert_eq!(decode_read_bytewise(&frame), payload);
    // Write-side: deterministic 1..=16 byte chunks, then flush.
    let mut rng = datagen::SplitMix64::new(0x00C0_FFEE);
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    let mut pos = 0;
    while pos < frame.len() {
        let n = (rng.next_u32() & 15) as usize + 1;
        let end = (pos + n).min(frame.len());
        dec.write_all(&frame[pos..end]).unwrap();
        pos = end;
    }
    dec.flush().unwrap();
    assert_eq!(out, payload);
}

#[test]
fn truncated_and_too_small_decompression_errors() {
    let data = datagen::mixed_data(0.5, 2048);
    let frame = Compressor::new(3).unwrap().compress(&data).unwrap();
    let mut d = Decompressor::default();
    // Missing the last byte: no complete frame.
    assert_matches!(
        d.decompress(&frame[..frame.len() - 1], data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    // Destination one byte short: DestinationTooSmall, not silent success.
    let mut dst = vec![0u8; data.len() - 1];
    assert_matches!(
        d.decompress_to_slice(&frame, &mut dst),
        Err(e) if matches!(e, Error::DestinationTooSmall)
            && e.to_string() == "destination buffer is too small"
    );
    // Exact destination succeeds and is byte-exact.
    let mut dst = vec![0u8; data.len()];
    let n = d.decompress_to_slice(&frame, &mut dst).unwrap();
    assert_eq!(n, data.len());
    assert_eq!(dst, data);
    // Write-side Decoder fed a truncated frame errors at flush.
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&frame[..frame.len() - 1]).unwrap();
    assert_matches!(
        dec.flush(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

// ---------------------------------------------------------------------------
// NULL output / NULL input equivalents: empty input and empty output.
// ---------------------------------------------------------------------------

#[test]
fn empty_input_and_empty_output_equivalents() {
    let mut c = Compressor::new(1).unwrap();
    let frame = c.compress(&[]).unwrap();
    assert_eq!(
        Decompressor::default().decompress(&frame, 0).unwrap(),
        Vec::<u8>::new()
    );
    let mut dst = Vec::new();
    let n = Decompressor::default()
        .decompress_into_vec(&frame, &mut dst)
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(dst, Vec::<u8>::new());
    // Empty destination slice for an empty frame.
    let mut zero = [0u8; 0];
    assert_eq!(
        Decompressor::default()
            .decompress_to_slice(&frame, &mut zero)
            .unwrap(),
        0
    );
    // Encoder with no input finishes to a decodable empty frame; a
    // WriteDecoder flush with no input is a no-op.
    let mut buf = Vec::new();
    let enc = Encoder::new(&mut buf, 1).unwrap();
    enc.finish().unwrap();
    assert_eq!(decode_read(&buf), Vec::<u8>::new());
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.flush().unwrap();
    assert_eq!(out, Vec::<u8>::new());
    // compress_to_buffer with empty source writes a frame into a Vec.
    let mut dst = Vec::new();
    let n = Compressor::new(1)
        .unwrap()
        .compress_to_buffer(&[], &mut dst)
        .unwrap();
    assert_eq!(n, dst.len());
    assert_eq!(
        Decompressor::default().decompress(&dst, 0).unwrap(),
        Vec::<u8>::new()
    );
}

// ---------------------------------------------------------------------------
// compress_srcSize: exact, too large, too small, !contentSizeFlag.
// ---------------------------------------------------------------------------

#[test]
fn pledged_src_size_exact_too_large_too_small() {
    let data = datagen::mixed_data(0.5, 4096);
    let mut c = Compressor::new(1).unwrap();
    c.set_pledged_src_size(Some(data.len() as u64));
    let frame = c.compress(&data).unwrap();
    assert_eq!(zstd::decompressed_size(&frame), Some(data.len() as u64));
    assert_eq!(
        Decompressor::default()
            .decompress(&frame, data.len())
            .unwrap(),
        data
    );

    let mut c = Compressor::new(1).unwrap();
    c.set_pledged_src_size(Some((data.len() + 1) as u64));
    assert_matches!(
        c.compress(&data),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    let mut c = Compressor::new(1).unwrap();
    c.set_pledged_src_size(Some((data.len() - 1) as u64));
    assert_matches!(
        c.compress(&data),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    // !contentSizeFlag with a wrong pledged size still errors.
    let mut c = Compressor::new(1).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(false)).unwrap();
    c.set_pledged_src_size(Some((data.len() - 200) as u64));
    assert_matches!(
        c.compress(&data),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    // Stream side: mismatched pledged size errors at flush.
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 1).unwrap();
    enc.set_pledged_src_size(Some(999));
    enc.write_all(&data).unwrap();
    assert_matches!(
        enc.flush(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput
            && e.to_string() == "invalid argument: pledged size does not match actual input size"
    );
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 1).unwrap();
    enc.set_pledged_src_size(Some(data.len() as u64));
    enc.write_all(&data).unwrap();
    enc.finish().unwrap();
    assert_eq!(decode_read(&buf), data);
}

// ---------------------------------------------------------------------------
// Context reuse: same Compressor, level 19, pledged 513 then 1025.
// ---------------------------------------------------------------------------

#[test]
fn context_reuse_two_pledged_sizes_level_19() {
    let data = datagen::mixed_data(0.5, 1025);
    let mut c = Compressor::new(19).unwrap();
    c.set_pledged_src_size(Some(513));
    let frame1 = c.compress(&data[..513]).unwrap();
    assert_eq!(
        Decompressor::default().decompress(&frame1, 513).unwrap(),
        &data[..513]
    );
    c.set_pledged_src_size(Some(1025));
    let frame2 = c.compress(&data).unwrap();
    assert_eq!(
        Decompressor::default().decompress(&frame2, 1025).unwrap(),
        data
    );
}

// ---------------------------------------------------------------------------
// decompressStream single pass on an empty frame (bulk / read equivalents).
// ---------------------------------------------------------------------------

#[test]
fn single_pass_on_empty_frame() {
    let frame = Compressor::new(1).unwrap().compress(&[]).unwrap();
    assert_eq!(
        Decompressor::default().decompress(&frame, 0).unwrap(),
        Vec::<u8>::new()
    );
    assert_eq!(decode_read(&frame), Vec::<u8>::new());
    assert_eq!(decode_read_bytewise(&frame), Vec::<u8>::new());
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, Vec::<u8>::new());
}

// ---------------------------------------------------------------------------
// Stable-buffer equivalents: compress_to_buffer / compress_to_slice reuse,
// compress2 (bulk compress) does not change user parameters (observable via
// header flags and deterministic re-compression).
// (stableInBuffer/stableOutBuffer themselves are N-A.)
// ---------------------------------------------------------------------------

#[test]
fn compress_to_buffer_reuse_and_parameters_persist() {
    let data = datagen::mixed_data(0.5, 4096);
    let mut c = Compressor::new(1).unwrap();
    c.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(true)).unwrap();
    let mut dst = Vec::new();
    let n1 = c.compress_to_buffer(&data, &mut dst).unwrap();
    let frame1 = dst[..n1].to_vec();
    let n2 = c.compress_to_buffer(&data, &mut dst).unwrap();
    assert_eq!(n2, n1);
    assert_eq!(dst[..n2], frame1, "re-compression must be deterministic");
    let (header, _) = parse_header(&frame1[4..]).unwrap();
    assert!(header.checksum);
    assert_eq!(header.content_size, Some(data.len() as u64));
    assert_eq!(
        Decompressor::default()
            .decompress(&frame1, data.len())
            .unwrap(),
        data
    );
    // Too-small slice errors and leaves the slice untouched.
    let mut small = vec![0xA5u8; 4];
    assert_matches!(
        c.compress_to_slice(&data, &mut small),
        Err(e) if matches!(e, Error::DestinationTooSmall)
            && e.to_string() == "destination buffer is too small"
    );
    assert_eq!(small, vec![0xA5u8; 4]);
}

// ---------------------------------------------------------------------------
// maxWindowSize < frame requirement.
// ---------------------------------------------------------------------------

#[test]
fn window_log_max_below_frame_requirement_errors() {
    let data = datagen::mixed_data(0.5, 8192);
    let mut c = Compressor::new(3).unwrap();
    c.window_log(NonZeroU8::new(17)).unwrap();
    let frame = c.compress(&data).unwrap();
    let mut d = Decompressor::default();
    d.window_log_max(NonZeroU8::new(10)).unwrap();
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
    // Stream write Decoder: WindowLogMax(10) errors at flush.
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.set_parameter(DParameter::WindowLogMax(10)).unwrap();
    dec.write_all(&frame).unwrap();
    assert_matches!(
        dec.flush(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid frame header"
    );
}

// ---------------------------------------------------------------------------
// Dictionary source size / level; dictID retrieval; masked dictID.
// ---------------------------------------------------------------------------

#[test]
fn dictionary_source_sizes_and_levels() {
    let dict = dict_pattern();
    for level in [1, 3, 5, 9, 16] {
        let enc_dict = EncoderDictionary::try_new(&dict, level).unwrap();
        let dec_dict = DecoderDictionary::try_new(&dict).unwrap();
        for size in [512usize, 1024, 2048, 4096, 8192] {
            let data: Vec<u8> = (0..size)
                .map(|i| u8::try_from((i * 11 + 5) % 256).unwrap_or_default())
                .collect();
            let frame = Compressor::with_prepared_dictionary(&enc_dict)
                .unwrap()
                .compress(&data)
                .unwrap();
            let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
            assert_eq!(
                d.decompress(&frame, data.len()).unwrap(),
                data,
                "level {level} size {size}"
            );
        }
    }
}

#[test]
fn prepared_dict_id_in_header_and_masked_dict_id() {
    let dict = trained_dict();
    let enc_dict = EncoderDictionary::try_copy(&dict, 3).unwrap();
    let dec_dict = DecoderDictionary::try_copy(&dict).unwrap();
    let data = datagen::mixed_data(0.5, 2048);
    let mut c = Compressor::with_prepared_dictionary(&enc_dict).unwrap();
    let frame = c.compress(&data).unwrap();
    let (header, _) = parse_header(&frame[4..]).unwrap();
    assert!(header.dict_id.is_some(), "trained dict must emit a dictID");
    let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    // Masked: DictIdFlag(false) omits the dictID from the header, and the
    // prepared dictionary still decodes it.
    let mut c = Compressor::with_prepared_dictionary(&enc_dict).unwrap();
    c.set_parameter(CParameter::DictIdFlag(false)).unwrap();
    let masked = c.compress(&data).unwrap();
    let (header2, _) = parse_header(&masked[4..]).unwrap();
    assert_eq!(header2.dict_id, None);
    let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
    assert_eq!(d.decompress(&masked, data.len()).unwrap(), data);
}

// ---------------------------------------------------------------------------
// decompressStream with dictionary / ddict / prefix, initDStream* forms.
// (DCtx reset/session semantics are N-A; clearing is via set_dictionary.)
// ---------------------------------------------------------------------------

#[test]
fn decompress_with_dictionary_and_clearing() {
    let dict = dict_pattern();
    let data: Vec<u8> = dict[1000..3000].to_vec();
    let frame = Compressor::with_dictionary(1, &dict)
        .unwrap()
        .compress(&data)
        .unwrap();
    // Without a dictionary the frame fails (it matches into the dict).
    assert_matches!(
        Decompressor::default().decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    assert_eq!(
        d.decompress(&frame, data.len()).unwrap(),
        data,
        "dictionary persists"
    );
    d.set_dictionary(&[]).unwrap();
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    d.set_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn decompress_with_prepared_ddict_and_clearing() {
    let dict = dict_pattern();
    let data: Vec<u8> = dict[1000..3000].to_vec();
    let enc_dict = EncoderDictionary::try_new(&dict, 1).unwrap();
    let frame = Compressor::with_prepared_dictionary(&enc_dict)
        .unwrap()
        .compress(&data)
        .unwrap();
    let dec_dict = DecoderDictionary::try_new(&dict).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&dec_dict);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    d.set_dictionary(&[]).unwrap();
    assert_matches!(
        d.decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    d.set_prepared_dictionary(&dec_dict);
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

#[test]
fn prefix_compress_and_decompress_single_use() {
    let prefix = dict_pattern();
    let data: Vec<u8> = prefix[1000..3000].to_vec();
    // Bulk single-use prefix.
    let mut c = Compressor::new(1).unwrap();
    let frame = c.compress_with_prefix(&data, &prefix).unwrap();
    assert_matches!(
        Decompressor::default().decompress(&frame, data.len()),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    let mut d = Decompressor::with_dictionary(&prefix).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    // The prefix is not persisted: a plain compress of the same data
    // (no prefix) decodes without a dictionary.
    let plain = c.compress(&data).unwrap();
    assert_eq!(
        Decompressor::default()
            .decompress(&plain, data.len())
            .unwrap(),
        data
    );
    // Stream refPrefix forms.
    let mut buf = Vec::new();
    let mut enc = Encoder::with_ref_prefix(&mut buf, 1, &prefix).unwrap();
    enc.write_all(&data).unwrap();
    enc.finish().unwrap();
    let mut dec = ReadDecoder::with_ref_prefix(buf.as_slice(), &prefix).unwrap();
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, data);
    // A rejected header with a prefix set still errors.
    let bad: [u8; 6] = [0x28, 0xb5, 0x2f, 0xfd, 0x08, 0x00];
    assert_matches!(
        Decompressor::with_dictionary(&prefix)
            .unwrap()
            .decompress(&bad, 0),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}

// ---------------------------------------------------------------------------
// initCStream_advanced / srcSize requestedParams spirit: level and params
// persist across compressions; UNKNOWN pledged size maps to None.
// ---------------------------------------------------------------------------

#[test]
fn requested_params_persist_and_unknown_pledged() {
    let data = datagen::mixed_data(0.5, 4096);
    let mut c = Compressor::new(11).unwrap();
    c.set_parameter(CParameter::WindowLog(17)).unwrap();
    c.set_parameter(CParameter::HashLog(20)).unwrap();
    c.set_parameter(CParameter::ChainLog(20)).unwrap();
    c.set_parameter(CParameter::SearchLog(10)).unwrap();
    c.set_parameter(CParameter::MinMatch(4)).unwrap();
    c.set_parameter(CParameter::TargetLength(1024)).unwrap();
    c.set_pledged_src_size(None); // ZSTD_CONTENTSIZE_UNKNOWN
    let frame1 = c.compress(&data).unwrap();
    let frame2 = c.compress(&data).unwrap();
    assert_eq!(
        frame1, frame2,
        "params persist: re-compression is identical"
    );
    assert_eq!(
        Decompressor::default()
            .decompress(&frame1, data.len())
            .unwrap(),
        data
    );
    // Level 9 with pledged 0 + contentSizeFlag on empty input records 0.
    let mut c = Compressor::new(9).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(true)).unwrap();
    c.set_pledged_src_size(Some(0));
    let empty = c.compress(&[]).unwrap();
    assert_eq!(zstd::decompressed_size(&empty), Some(0));
    assert_eq!(
        Decompressor::default().decompress(&empty, 0).unwrap(),
        Vec::<u8>::new()
    );
    // Unknown pledged size on empty input records no content size.
    let mut c = Compressor::new(9).unwrap();
    c.set_pledged_src_size(None);
    let empty2 = c.compress(&[]).unwrap();
    assert_eq!(zstd::decompressed_size(&empty2), Some(0)); // include_contentsize default records actual len
    let mut c = Compressor::new(9).unwrap();
    c.set_parameter(CParameter::ContentSizeFlag(false)).unwrap();
    c.set_pledged_src_size(None);
    let empty3 = c.compress(&[]).unwrap();
    assert_eq!(zstd::decompressed_size(&empty3), None);
}

// ---------------------------------------------------------------------------
// hashLog=29 + searchLog=4 (Lazy, windowLog 29).
// ---------------------------------------------------------------------------

#[test]
fn lazy_hash_log_29_search_log_4() {
    let data = datagen::mixed_data(0.5, 262_144);
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(CParameter::Strategy(Strategy::Lazy))
        .unwrap();
    c.set_parameter(CParameter::SearchLog(4)).unwrap();
    c.set_parameter(CParameter::WindowLog(29)).unwrap();
    c.set_parameter(CParameter::HashLog(29)).unwrap();
    c.set_parameter(CParameter::ChecksumFlag(true)).unwrap();
    let frame = c.compress(&data).unwrap();
    assert_eq!(
        Decompressor::default()
            .decompress(&frame, data.len())
            .unwrap(),
        data
    );
}

// ---------------------------------------------------------------------------
// Hand-built frames: wildcopy, small sequences section.
// ---------------------------------------------------------------------------

#[test]
fn wildcopy_frame_decompresses_exactly() {
    let frame: Vec<u8> = [
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x00, 0x4c, 0x00, 0x00, 0x10, 0x61, 0x61, 0x01, 0x00, 0x00,
        0x2a, 0x80, 0x05, 0x44, 0x00, 0x00, 0x08, 0x62, 0x01, 0x00, 0x00, 0x2a, 0x20, 0x04, 0x5d,
        0x00, 0x00, 0x00, 0x03, 0x40, 0x00, 0x00, 0x64, 0x60, 0x27, 0xb0, 0xe0, 0x0c, 0x67, 0x62,
        0xce, 0xe0,
    ]
    .into_iter()
    .collect();
    let mut expected = vec![b'a'; 517];
    expected.extend(vec![b'b'; 516]);
    expected.extend(vec![b'b'; 27]);
    expected.extend(vec![b'a'; 3]);
    assert_eq!(
        Decompressor::default()
            .decompress(&frame, expected.len())
            .unwrap(),
        expected
    );
    assert_eq!(decode_read(&frame), expected);
}

#[test]
fn small_sequences_section_frame_decompresses_exactly() {
    let frame: Vec<u8> = [
        0x28, 0xb5, 0x2f, 0xfd, 0x24, 0x3c, 0x35, 0x01, 0x00, 0xf0, 0x85, 0x08, 0xc2, 0xc4, 0x70,
        0xcf, 0xd7, 0xc0, 0x96, 0x7e, 0x4c, 0x6b, 0xa9, 0x8b, 0xbc, 0xc5, 0xb6, 0xd9, 0x7f, 0x4c,
        0xf1, 0x05, 0xa6, 0x54, 0xef, 0xac, 0x69, 0x94, 0x89, 0x1c, 0x03, 0x44, 0x0a, 0x07, 0x00,
        0xb4, 0x04, 0x80, 0x40, 0x0a, 0xa4,
    ]
    .into_iter()
    .collect();
    let expected: Vec<u8> = [
        0x85, 0x08, 0xc2, 0xc4, 0x70, 0xcf, 0xd7, 0xc0, 0x96, 0x7e, 0x85, 0x08, 0xc2, 0xc4, 0x70,
        0xcf, 0xd7, 0xc0, 0x96, 0x7e, 0x4c, 0x6b, 0xa9, 0x8b, 0xbc, 0xc5, 0xb6, 0xd9, 0x7f, 0x4c,
        0x4c, 0x6b, 0xa9, 0x8b, 0xbc, 0xc5, 0xb6, 0xd9, 0x7f, 0x4c, 0xf1, 0x05, 0xa6, 0x54, 0xef,
        0xac, 0x69, 0x94, 0x89, 0x1c, 0xf1, 0x05, 0xa6, 0x54, 0xef, 0xac, 0x69, 0x94, 0x89, 0x1c,
    ]
    .into_iter()
    .collect();
    assert_eq!(expected.len(), 60);
    assert_eq!(
        Decompressor::default().decompress(&frame, 60).unwrap(),
        expected
    );
}

// ---------------------------------------------------------------------------
// Raw block streamed (negative level) via chunked write Decoder.
// ---------------------------------------------------------------------------

#[test]
fn raw_block_streamed_via_chunked_decoder() {
    let data = datagen::noise_data(0.0, 10_000);
    let frame = Compressor::new(-10_000).unwrap().compress(&data).unwrap();
    assert_eq!(write_decode_chunks(&frame, 100), data);
    assert_eq!(decode_read_bytewise(&frame), data);
}

// ---------------------------------------------------------------------------
// Dictionary + uncompressible + small blocks (offset-table validity spirit).
// ---------------------------------------------------------------------------

#[test]
fn dictionary_uncompressible_and_small_blocks_roundtrip() {
    let dict = dict_pattern();
    let mut data = datagen::noise_data(0.0, 128 * 1024);
    data.extend_from_slice(&datagen::mixed_data(0.05, 128 * 1024 - 256));
    data.extend_from_slice(&dict[256..256 + 128]);
    data.extend_from_slice(&dict[128..128 + 128]);
    let frame = Compressor::with_dictionary(3, &dict)
        .unwrap()
        .compress(&data)
        .unwrap();
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);

    // Small 6-byte blocks flushed repeatedly, then long dict segments.
    let mut buf = Vec::new();
    let mut enc = Encoder::with_dictionary(&mut buf, 3, &dict).unwrap();
    for _ in 0..100 {
        enc.write_all(b"ffffff").unwrap();
        enc.flush().unwrap();
    }
    for offset in (0..=1024)
        .step_by(128)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let seg = &dict[offset..offset + 128];
        enc.write_all(seg).unwrap();
        enc.flush().unwrap();
    }
    enc.finish().unwrap();
    let mut expected = Vec::new();
    for _ in 0..100 {
        expected.extend_from_slice(b"ffffff");
    }
    for offset in (0..=1024)
        .step_by(128)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        expected.extend_from_slice(&dict[offset..offset + 128]);
    }
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&buf, expected.len()).unwrap(), expected);
}

// ---------------------------------------------------------------------------
// Legacy frames header rejection; single-shot fallback for magicless.
// ---------------------------------------------------------------------------

#[test]
fn legacy_frame_header_rejected() {
    let legacy: Vec<u8> = vec![0x26, 0xb5, 0x2f, 0xfd, 0x50, 0x91, 0xfd, 0xd8, 0xb5];
    assert_matches!(
        Decompressor::default().decompress(&legacy, 0),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
    );
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.write_all(&legacy).unwrap();
    assert_matches!(
        dec.flush(),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
    let mut r = ReadDecoder::new(&legacy[..]);
    let mut sink = Vec::new();
    assert_matches!(
        r.read_to_end(&mut sink),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData && e.to_string() == "invalid block"
    );
}

#[test]
fn magicless_single_shot_fallback() {
    let data = datagen::mixed_data(0.5, 4096);
    let mut c = Compressor::new(3).unwrap();
    c.set_parameter(CParameter::Format(FrameFormat::Magicless))
        .unwrap();
    let frame = c.compress(&data).unwrap();
    assert!(!frame.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
    // Header is directly at offset 0.
    let (header, _) = parse_header(&frame).unwrap();
    assert_eq!(header.content_size, Some(data.len() as u64));
    let mut d = Decompressor::default();
    d.set_parameter(DParameter::Format(FrameFormat::Magicless))
        .unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
    // Stream magicless round-trip.
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.set_parameter(CParameter::Format(FrameFormat::Magicless))
        .unwrap();
    enc.write_all(&data).unwrap();
    enc.finish().unwrap();
    let mut out = Vec::new();
    let mut dec = WriteDecoder::new(&mut out);
    dec.set_parameter(DParameter::Format(FrameFormat::Magicless))
        .unwrap();
    dec.write_all(&buf).unwrap();
    dec.flush().unwrap();
    assert_eq!(out, data);
}

// ---------------------------------------------------------------------------
// MT: too large / too small / exact pledged srcSize; new input while
// flushing; threads + dictionary; decompress large MT frame.
// ---------------------------------------------------------------------------

#[test]
fn mt_pledged_src_size_too_large_too_small_exact() {
    let data = datagen::mixed_data(0.5, 4 * 1024 * 1024);
    let mut c = Compressor::new(3).unwrap();
    c.multithread(Some(2));
    c.set_parameter(CParameter::JobSize(1 << 20)).unwrap();
    c.set_pledged_src_size(Some((data.len() + 1) as u64));
    assert_matches!(
        c.compress(&data),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    c.set_pledged_src_size(Some((data.len() - 1) as u64));
    assert_matches!(
        c.compress(&data),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual size"
    );
    c.set_pledged_src_size(Some(data.len() as u64));
    let frame = c.compress(&data).unwrap();
    assert_eq!(zstd::decompressed_size(&frame), Some(data.len() as u64));
    assert_eq!(
        Decompressor::default()
            .decompress(&frame, data.len())
            .unwrap(),
        data
    );
}

#[test]
fn mt_new_input_after_flush_belongs_to_next_frame() {
    let first = datagen::mixed_data(0.5, 2 * 1024 * 1024);
    let second = datagen::noise_data(0.0, 1024 * 1024);
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 3).unwrap();
    enc.multithread(Some(2));
    enc.set_parameter(CParameter::JobSize(1 << 20)).unwrap();
    enc.write_all(&first).unwrap();
    enc.flush().unwrap();
    let first_frame = enc.get_ref();
    assert_eq!(
        Decompressor::default()
            .decompress(first_frame, first.len())
            .unwrap(),
        first
    );
    enc.write_all(&second).unwrap();
    enc.finish().unwrap();
    let mut expected = first.clone();
    expected.extend_from_slice(&second);
    assert_eq!(
        Decompressor::default()
            .decompress(&buf, expected.len())
            .unwrap(),
        expected
    );
    assert_eq!(write_decode_chunks(&buf, 1000), expected);
}

#[test]
fn mt_threads_with_dictionary_roundtrip() {
    let dict = dict_pattern();
    let mut data = datagen::mixed_data(0.5, 2 * 1024 * 1024);
    data.extend_from_slice(&dict[..2048]);
    let mut c = Compressor::with_dictionary(3, &dict).unwrap();
    c.multithread(Some(2));
    c.set_parameter(CParameter::JobSize(1 << 20)).unwrap();
    let frame = c.compress(&data).unwrap();
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&frame, data.len()).unwrap(), data);
}

// ---------------------------------------------------------------------------
// Scaled fuzzerTests / fuzzerTests_newAPI mini-loops: random chunk
// compress/flush + chunked decompress, noisy input, parameter messing.
// ---------------------------------------------------------------------------

#[test]
fn fuzzer_mini_loop_random_chunks_and_noise() {
    let base = datagen::mixed_data(0.5, 16 * 1024);
    let mut rng = datagen::SplitMix64::new(0xF0D5);
    for _iter in 0..8 {
        let mut enc_buf = Vec::new();
        let mut enc = Encoder::new(&mut enc_buf, 3).unwrap();
        enc.set_parameter(CParameter::ChecksumFlag(rng.next_u32() & 1 == 1))
            .unwrap();
        enc.set_parameter(CParameter::ContentSizeFlag(rng.next_u32() & 1 == 1))
            .unwrap();
        enc.set_parameter(CParameter::DictIdFlag(rng.next_u32() & 1 == 1))
            .unwrap();
        let total = 1 + (rng.next_u32() % 4096) as usize;
        let mut pos = 0;
        let mut produced = Vec::new();
        while pos < total {
            let chunk = ((rng.next_u32() % 512) as usize + 1).min(total - pos);
            produced.extend_from_slice(&base[pos..pos + chunk]);
            enc.write_all(&base[pos..pos + chunk]).unwrap();
            pos += chunk;
            if rng.next_u32().trailing_zeros() >= 4 {
                enc.flush().unwrap();
            }
        }
        enc.finish().unwrap();
        assert_eq!(decode_read(&enc_buf), produced, "clean round-trip");
        // Noise inserted into the compressed stream: decode must error
        // or stop early, never produce the original data silently.
        let mut noisy = enc_buf.clone();
        let mid = noisy.len() / 2;
        noisy[mid] ^= 0xFF;
        let mut r = ReadDecoder::new(&noisy[..]);
        let mut sink = Vec::new();
        let result = r.read_to_end(&mut sink);
        assert!(
            result.is_err() || sink != produced,
            "noise must not decode silently"
        );
    }
}

#[test]
fn fuzzer_new_api_mini_loop_params_and_double_compress() {
    let data = datagen::mixed_data(0.5, 8192);
    for (level, window, hash, chain, search) in [
        (1, 17u32, 20u32, 20u32, 10u32),
        (3, 18, 21, 21, 8),
        (5, 17, 19, 19, 6),
    ] {
        let mut c = Compressor::new(level).unwrap();
        c.set_parameter(CParameter::WindowLog(window)).unwrap();
        c.set_parameter(CParameter::HashLog(hash)).unwrap();
        c.set_parameter(CParameter::ChainLog(chain)).unwrap();
        c.set_parameter(CParameter::SearchLog(search)).unwrap();
        c.set_parameter(CParameter::MinMatch(4)).unwrap();
        c.set_parameter(CParameter::TargetLength(1024)).unwrap();
        c.set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
        let frame1 = c.compress(&data).unwrap();
        let frame2 = c.compress(&data).unwrap();
        assert_eq!(frame1, frame2, "same params must be deterministic");
        assert_eq!(
            Decompressor::default()
                .decompress(&frame1, data.len())
                .unwrap(),
            data
        );
    }
}
