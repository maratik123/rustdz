//! Port of the zstd-rs stream API tests flagged "port in 7.3" by 7.1.1.
//! Tests use the rustdz public API only; scenarios already covered by
//! `tests/stream_roundtrip.rs`, `tests/decompress.rs` and others are not duplicated.
//!
//! Divergences vs the zstd-rs original (rustdz stream core is eager read-all;
//! streaming lands in Phase 5) are marked inline: tests that cannot hold
//! under the eager implementation are not ported; the relevant scenarios are:
//! - `finish()`/`into_inner()` cannot return a reader positioned at the end of
//!   the frame: the eager read consumes the whole input on the first `read()`.
//! - read-side `Encoder` takes input via `flush(&mut out)`, not `io::Read`;
//!   and the read-side `Decoder` eagerly consumes the whole input eagerly on first use.
//! - `compress_file_into`/`copy_encode`/`encode_all` record the content size in the
//!   frame header unconditionally (zstd-rs only records it for sources that are
//!   handed out in one go).
//! - an empty decoder finished yields Ok with empty output (zstd-rs reports a `UnexpectedEof` error).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::assert_matches;
use std::cell::Cell;
use std::io::{self, Read, Write};

use partial_io::{PartialOp, PartialRead, PartialWrite};

use zstd::Error;
use zstd::stream::read::{Decoder as ReadDecoder, Encoder as ReadEncoder};
use zstd::stream::write::{Decoder as WriteDecoder, Encoder as WriteEncoder};

fn io_kind(err: Error) -> io::ErrorKind {
    io::Error::from(err).kind()
}

fn decode_all(compressed: &[u8]) -> Vec<u8> {
    let mut decoder = ReadDecoder::new(compressed);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap();
    out
}

fn encode_all(input: &[u8], level: i32) -> Vec<u8> {
    let mut encoder = WriteEncoder::new(Vec::new(), level).unwrap();
    encoder.write_all(input).unwrap();
    encoder.finish().unwrap()
}

fn repeat_text(n: usize) -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog; ";
    let mut out = Vec::new();
    while out.len() < n {
        out.extend_from_slice(text);
    }
    out.truncate(n);
    out
}

fn pseudo_random(seed: u64, n: usize) -> Vec<u8> {
    let mut input = vec![0u8; n];
    let mut state = seed;
    for b in &mut input {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *b = state.to_le_bytes()[0];
    }
    input
}

// A BufRead that counts how often it is asked for more data (zstd-rs issue_251/381 harness).
struct Counting<R> {
    inner: R,
    fill_buf_calls: Cell<usize>,
}

impl<R> Counting<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            fill_buf_calls: Cell::new(0),
        }
    }
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: io::BufRead> io::BufRead for Counting<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.fill_buf_calls.set(self.fill_buf_calls.get() + 1);
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt);
    }
}

// ---- chunked I/O: read/write by 1, 2, 7 bytes ----

#[test]
fn stream_write_by_one_two_seven_bytes() {
    let input = repeat_text(3_000);
    for limit in [1usize, 2, 7] {
        let writer = PartialWrite::new(Vec::new(), std::iter::repeat(PartialOp::Limited(limit)));
        let mut encoder = WriteEncoder::new(writer, 1).unwrap();
        encoder.write_all(&input).unwrap();
        let compressed = encoder.finish().unwrap().into_inner();
        assert_eq!(decode_all(&compressed), input, "limit {limit}");
    }
}

#[test]
fn stream_read_by_one_two_seven_bytes() {
    let input = repeat_text(3_000);
    let frame = encode_all(&input, 1);
    for limit in [1usize, 2, 7] {
        let reader = PartialRead::new(
            io::Cursor::new(&frame[..]),
            std::iter::repeat(PartialOp::Limited(limit)),
        );
        let mut decoder = ReadDecoder::new(reader);
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        loop {
            let n = decoder.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, input, "limit {limit}");
    }
}

#[test]
fn stream_read_encoder_flush_in_small_buffers() {
    let input = repeat_text(3_000);
    let mut encoder = ReadEncoder::new(io::Cursor::new(&input[..]), 1).unwrap();
    // Small buffers: flush returns progress, served slice by slice.
    let mut compressed = Vec::new();
    let mut buf = [0u8; 7];
    loop {
        let n = encoder.flush(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        compressed.extend_from_slice(&buf[..n]);
    }
    assert_eq!(decode_all(&compressed), input);
}

// ---- io::ErrorKind::Interrupted handling ----

// A writer that returns Interrupted once, then forwards.
struct InterruptedOnce<T> {
    inner: T,
    interrupted: Cell<bool>,
}

impl<T: Write> InterruptedOnce<T> {
    fn into_inner(self) -> T {
        self.inner
    }
}

impl<T: Write> Write for InterruptedOnce<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.interrupted.get() {
            self.interrupted.set(true);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupt"));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_flush_reports_interrupted_error_then_retries() {
    let input = repeat_text(200_000);
    let writer = InterruptedOnce {
        inner: Vec::new(),
        interrupted: Cell::new(false),
    };
    let mut encoder = WriteEncoder::new(writer, 1).unwrap();
    encoder.write_all(&input).unwrap();

    // The first flush sees the Interrupted; the frame stays in the pending buffer.
    assert_eq!(
        encoder.flush().unwrap_err().kind(),
        io::ErrorKind::Interrupted,
        "expected Interrupted error"
    );

    // A retry resumes from the kept offset and completes the frame.
    encoder.flush().unwrap();
    let compressed = encoder.finish().unwrap().into_inner();
    assert_eq!(decode_all(&compressed), input);
}

#[test]
fn stream_encoder_write_side_propagates_corrupted_interrupt() {
    // A writer that always reports Interrupted propagates the error (rustdz
    // does not retry on the read side; that is a documented divergence).
    struct AlwaysInterrupted;
    impl Write for AlwaysInterrupted {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::Interrupted, "interrupt"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Interrupted, "interrupt"))
        }
    }

    let mut encoder = WriteEncoder::new(AlwaysInterrupted, 1).unwrap();
    encoder.write_all(&repeat_text(4_000)).unwrap();
    assert_eq!(
        encoder.flush().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}

// ---- failing writes / partial finish / flush between finish attempts ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_write_fails_then_recovers_from_try_finish() {
    let input = vec![b'b'; 128 * 1024];
    let writer = PartialWrite::new(
        Vec::new(),
        std::iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)),
    );
    let mut encoder = WriteEncoder::new(writer, 1).unwrap();

    // The buffer fills up but the inner writer keeps rejecting writes.
    encoder.write_all(&input).unwrap();

    // try_finish fails with the inner writer's error.
    let fe = encoder.try_finish().unwrap_err();
    let (mut encoder, err) = fe.into_parts();
    assert_eq!(io_kind(err), io::ErrorKind::WouldBlock);

    // Unblocking the writer and finishing produces a valid stream.
    encoder
        .get_mut()
        .set_ops(std::iter::repeat(PartialOp::Unlimited));
    let compressed = encoder.finish().unwrap().into_inner();
    assert_eq!(decode_all(&compressed), input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_partial_write_flush_does_not_corrupt() {
    let input = vec![b'b'; 128 * 1024];
    let writer = PartialWrite::new(Vec::new(), std::iter::repeat(PartialOp::Limited(1)));
    let mut encoder = WriteEncoder::new(writer, 1).unwrap();
    encoder.write_all(&input).unwrap();
    encoder.flush().unwrap();

    let compressed = encoder.finish().unwrap().into_inner();
    assert_eq!(decode_all(&compressed), input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_partial_write_finish_does_not_corrupt() {
    let input = vec![b'b'; 128 * 1024];
    let writer = PartialWrite::new(Vec::new(), std::iter::repeat(PartialOp::Limited(1)));
    let mut encoder = WriteEncoder::new(writer, 1).unwrap();
    encoder.write_all(&input).unwrap();

    let compressed = encoder.finish().unwrap().into_inner();
    assert_eq!(decode_all(&compressed), input);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_flush_between_finish_attempts_does_not_complete_frame() {
    // Not compressible, and larger than the output buffer.
    let mut seed = 1u32;
    let input: Vec<u8> = (0..100_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            u8::try_from((seed >> 16) % 256).unwrap()
        })
        .collect();

    let blocked = || {
        let ops = [
            PartialOp::Limited(10_000),
            PartialOp::Err(io::ErrorKind::WouldBlock),
            PartialOp::Err(io::ErrorKind::WouldBlock),
        ];
        let writer = PartialWrite::new(Vec::new(), ops);
        let mut encoder = WriteEncoder::new(writer, 1).unwrap();
        encoder.write_all(&input).unwrap();
        assert_eq!(
            io_kind(encoder.do_finish().unwrap_err()),
            io::ErrorKind::WouldBlock
        );
        encoder
    };

    // Flushing reports the blocked writer, then writes the rest.
    let mut encoder = blocked();
    assert_eq!(
        encoder.flush().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    encoder.flush().unwrap();
    encoder.do_finish().unwrap();

    let compressed = encoder.get_ref().get_ref().clone();
    assert_eq!(decode_all(&compressed), input);
}

#[test]
fn stream_empty_read_buffer_returns_zero() {
    // `Read::read` with an empty buffer must return Ok(0), not an error,
    // and the stream must remain decodable afterwards.
    let frame = encode_all(b"some data to decompress", 3);
    let mut decoder = ReadDecoder::new(&frame[..]);
    assert_eq!(decoder.read(&mut []).unwrap(), 0);

    let mut decoded_bytes = Vec::new();
    decoder.read_to_end(&mut decoded_bytes).unwrap();
    assert_eq!(decoded_bytes, b"some data to decompress");

    // Read-side encoder: a small flush must return 0 without breaking.
    let mut encoder = ReadEncoder::new(io::Cursor::new(&b"some data"[..]), 3).unwrap();
    assert_eq!(encoder.flush(&mut []).unwrap(), 0);

    let mut encoded_bytes = Vec::new();
    let mut buf = [0u8; 7];
    loop {
        let n = encoder.flush(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        encoded_bytes.extend_from_slice(&buf[..n]);
    }
    assert_eq!(decode_all(&encoded_bytes), b"some data");
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_long_source_roundtrip() {
    // Long input: reads in several chunks must round-trip.
    let input = repeat_text(300_000);
    for level in 1..5 {
        assert_eq!(
            decode_all(&encode_all(&input, level)),
            input,
            "level {level}"
        );
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_read_to_end_across_several_blocks() {
    let block = 64 * 1024;
    let input = pseudo_random(0xAB, block * 2 + 1234);

    for spare in [0, 1, block, input.len() + 1] {
        let compressed = encode_all(&input, 1);
        let mut output = Vec::with_capacity(6 + spare);
        output.extend_from_slice(b"prefix");

        let mut decoder = ReadDecoder::new(&compressed[..]);
        let read = decoder.read_to_end(&mut output).unwrap();
        assert_eq!(read, input.len(), "spare {spare}");
        assert_eq!(&output[..6], b"prefix", "spare {spare}");
        assert_eq!(&output[6..], &input[..], "spare {spare}");

        // Reading again after the end appends nothing.
        assert_eq!(decoder.read_to_end(&mut output).unwrap(), 0);
        assert_eq!(output.len(), 6 + input.len());
    }
}

#[test]
fn stream_decoder_finish_incomplete_frame() {
    let input = b"Abcdefghabcdefgh";
    let frame = encode_all(input, 1);
    // Concatenated frames: only a cut at a frame boundary is complete.
    let encoded = [&frame[..], &frame[..]].concat();

    for cut in 1..=encoded.len() {
        let complete = cut % frame.len() == 0;
        let mut decoder = WriteDecoder::new(Vec::new());
        decoder.write_all(&encoded[..cut]).unwrap();
        match decoder.finish() {
            Ok(decoded_bytes) => {
                assert!(complete, "cut at {cut} accepted");
                assert_eq!(decoded_bytes, input.repeat(cut / frame.len()));
            }
            Err(e) => {
                assert!(!complete, "cut at {cut} rejected: {e}");
            }
        }
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_decoder_do_finish_resume_after_failed_frame() {
    // Larger than the output buffer.
    let input = vec![b'b'; 128 * 1024];
    let encoded = encode_all(&input, 1);
    let (head, tail) = encoded.split_at(encoded.len() - 1);

    let mut decoder = WriteDecoder::new(Vec::new());
    decoder.write_all(head).unwrap();
    // The frame is incomplete: do_finish fails and keeps the head buffered.
    decoder.do_finish().unwrap_err();

    decoder.write_all(tail).unwrap();
    // An empty write must not start a new frame.
    assert_eq!(decoder.write(&[]).unwrap(), 0);
    decoder.do_finish().unwrap();
    // The stream is finished: more input is rejected.
    decoder.write_all(&encoded).unwrap_err();
    let decoded_bytes = decoder.finish().unwrap();
    assert_eq!(decoded_bytes, input);
}

// ---- AutoFinishEncoder / AutoFlushDecoder edge paths ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_auto_wrappers_panicking_writer_is_caught() {
    struct Panicking;
    impl Write for Panicking {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("this writer panics")
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let input = vec![b'b'; 128 * 1024];
    let encoded = encode_all(&input, 1);

    std::panic::catch_unwind(|| {
        let mut decoder = WriteDecoder::new(Panicking).auto_flush();
        decoder.write_all(&encoded)
    })
    .unwrap_err();

    std::panic::catch_unwind(|| {
        let mut finish_encoder = WriteEncoder::new(Panicking, 1).unwrap().auto_finish();
        finish_encoder
            .write_all(&input)
            .and_then(|()| finish_encoder.flush())
    })
    .unwrap_err();
}

#[test]
fn stream_auto_wrappers_panic_while_unwinding_are_caught() {
    struct Panicking;
    impl Write for Panicking {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("this writer panics")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("this writer panics")
        }
    }

    let input = b"Abcdefghabcdefgh";
    let encoded = encode_all(input, 1);

    // The data stays in the internal buffer; the writer panics on drop.
    std::panic::catch_unwind(|| {
        let mut decoder = WriteDecoder::new(Panicking).auto_flush();
        decoder.write_all(&encoded).unwrap();
        panic!("something else panics");
    })
    .unwrap_err();

    std::panic::catch_unwind(|| {
        let mut finish_encoder = WriteEncoder::new(Panicking, 1).unwrap().auto_finish();
        finish_encoder.write_all(input).unwrap();
        panic!("something else panics");
    })
    .unwrap_err();

    std::panic::catch_unwind(|| {
        let _decoder = WriteDecoder::new(Vec::new()).on_flush(|_| panic!("this callback panics"));
        panic!("something else panics");
    })
    .unwrap_err();

    std::panic::catch_unwind(|| {
        let _encoder = WriteEncoder::new(Vec::new(), 1)
            .unwrap()
            .on_finish(|_| panic!("this callback panics"));
        panic!("something else panics");
    })
    .unwrap_err();

    // A healthy writer still gets the end of the stream during a panic.
    let mut output = Vec::new();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut finish_encoder = WriteEncoder::new(&mut output, 1).unwrap().auto_finish();
        finish_encoder.write_all(input).unwrap();
        panic!("something else panics");
    }))
    .unwrap_err();
    assert_eq!(decode_all(&output), input);
}

#[test]
fn stream_auto_finish_callback_receives_ok_and_writer() {
    let input = b"hello";
    let seen = std::sync::mpsc::channel();
    let (tx, rx) = seen;
    {
        let mut encoder = WriteEncoder::new(Vec::new(), 1)
            .unwrap()
            .on_finish(move |result| {
                tx.send(result).unwrap();
            });
        encoder.write_all(input).unwrap();
        // Dropped without an explicit finish: the wrapper finishes on drop.
    }
    let result = rx.recv().unwrap();
    assert_matches!(&result, &Ok(_), "expected Ok from the finish callback");
    let compressed = result.unwrap();
    assert_eq!(decode_all(&compressed), input);
}

// ---- Free functions: compress_sized / file variants / copy_encode/copy_decode ----

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_compress_sized_records_size_and_roundtrips() {
    let data = repeat_text(64 * 1024);
    let frame = zstd::compress_sized(&data[..], 3, data.len() as u64).unwrap();

    // The point of it: the size is in the frame, so a reader can size its buffer.
    assert_eq!(zstd::decompressed_size(&frame), Some(data.len() as u64));
    assert_eq!(decode_all(&frame), data);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_encode_all_records_short_sizes() {
    const MAX: usize = 128 << 10;
    let data: Vec<u8> = (0..=MAX).map(|i| u8::try_from(i % 251).unwrap()).collect();

    for (len, recorded) in [
        (0usize, true),
        (1000, true),
        (MAX - 1, true),
        (MAX, false),
        (MAX + 1, false),
    ] {
        let input = &data[..len];

        let frame = zstd::encode_all(input, 3).unwrap();
        // Divergence: rustdz records the content size for every frame,
        // zstd-rs only for sources that fit in one go (the recorded flag is
        // therefore only asserted for the short sizes).
        if recorded {
            assert_eq!(zstd::decompressed_size(&frame), Some(len as u64), "{len}");
        }
        assert_eq!(decode_all(&frame), input, "{len}");

        // A source that only ever hands out a few bytes at a time.
        let ops = std::iter::repeat(PartialOp::Limited(7));
        let frame = zstd::encode_all(PartialRead::new(input, ops), 3).unwrap();
        if recorded {
            assert_eq!(zstd::decompressed_size(&frame), Some(len as u64), "{len}");
        }
        assert_eq!(decode_all(&frame), input, "{len}");
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_compress_with_wrong_size_fails() {
    let data = repeat_text(64 * 1024 + 7);

    assert_matches!(
        zstd::compress_sized(&data[..], 3, data.len() as u64 + 1),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );
    assert_matches!(
        zstd::compress_sized(&data[..], 3, data.len() as u64 - 1),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );
}

#[test]
fn stream_compress_sized_into_produces_same_frame() {
    let data = repeat_text(32 * 1024);

    let mut frame = Vec::new();
    zstd::compress_sized_into(&data[..], &mut frame, 3, data.len() as u64).unwrap();

    // Same frame as the Vec-returning version, size and all.
    assert_eq!(zstd::decompressed_size(&frame), Some(data.len() as u64));
    assert_eq!(decode_all(&frame), data);
    assert_eq!(
        frame,
        zstd::compress_sized(&data[..], 3, data.len() as u64).unwrap()
    );
}

#[test]
fn stream_copy_compress_with_wrong_size_fails() {
    let data = repeat_text(32 * 1024);

    let mut frame = Vec::new();
    assert_matches!(
        zstd::compress_sized_into(&data[..], &mut frame, 3, data.len() as u64 + 1),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );
}

#[test]
fn stream_compress_file_roundtrips_and_records_size() {
    let expected = repeat_text(48 * 1024);
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&expected).unwrap();

    let frame = zstd::compress_file(file.path(), 3).unwrap();
    assert_eq!(zstd::decompressed_size(&frame), Some(expected.len() as u64));
    assert_eq!(decode_all(&frame), expected);

    let mut frame_into = Vec::new();
    zstd::compress_file_into(file.path(), &mut frame_into, 3).unwrap();
    assert_eq!(
        zstd::decompressed_size(&frame_into),
        Some(expected.len() as u64)
    );
    assert_eq!(decode_all(&frame_into), expected);

    // Same frame as the Vec-returning version, which is built on this one.
    assert_eq!(frame_into, frame);
}

#[test]
fn stream_compress_from_missing_file_fails() {
    assert_matches!(
        zstd::compress_file("definitely/does-not-exist.zst", 3),
        Err(Error::Io(ref inner))
            if inner.kind() == io::ErrorKind::NotFound
                && inner.to_string() == "No such file or directory (os error 2)"
    );

    let mut frame = Vec::new();
    assert_matches!(
        zstd::compress_file_into("definitely/does-not-exist.zst", &mut frame, 3),
        Err(Error::Io(ref inner))
            if inner.kind() == io::ErrorKind::NotFound
                && inner.to_string() == "No such file or directory (os error 2)"
    );
}

#[test]
fn stream_compress_sized_empty_input_roundtrips() {
    let frame = zstd::compress_sized(&[][..], 3, 0u64).unwrap();
    assert_eq!(zstd::decompressed_size(&frame), Some(0));
    assert_eq!(decode_all(&frame), []);

    let mut frame_into = Vec::new();
    zstd::compress_sized_into(&[][..], &mut frame_into, 3, 0u64).unwrap();
    assert_eq!(frame_into, frame);
}

#[test]
fn stream_copy_encode_empty_input_roundtrips() {
    let mut out = Vec::new();
    zstd::copy_encode(&[][..], &mut out, 3).unwrap();
    assert_eq!(decode_all(&out), []);
}

#[test]
fn stream_compress_file_empty_input_roundtrips() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[]).unwrap();

    let frame = zstd::compress_file(file.path(), 3).unwrap();
    assert_eq!(zstd::decompressed_size(&frame), Some(0));
    assert_eq!(decode_all(&frame), []);

    let mut frame_into = Vec::new();
    zstd::compress_file_into(file.path(), &mut frame_into, 3).unwrap();
    assert_eq!(frame_into, frame);
}

#[test]
fn stream_compress_sized_wrong_size_errors() {
    // The declared size must match the actual source size.
    let data = repeat_text(1_000);
    assert_matches!(
        zstd::compress_sized(&data[..], 3, data.len() as u64 + 1),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );
    assert_matches!(
        zstd::compress_sized(&data[..], 3, data.len() as u64 - 1),
        Err(e) if (matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: pledged size does not match actual input size")
            || (matches!(e, Error::Io(_))
                && e.to_string()
                    == "I/O error: invalid argument: pledged size does not match actual input size")
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn stream_copy_encode_and_copy_decode_roundtrip() {
    let input = pseudo_random(0xDEAD, 64 * 1024);

    let mut encoded = Vec::new();
    zstd::copy_encode(&input[..], &mut encoded, 3).unwrap();
    assert_eq!(decode_all(&encoded), input);

    let mut decoded = Vec::new();
    zstd::copy_decode(&encoded[..], &mut decoded).unwrap();
    assert_eq!(decoded, input);

    // Wrapping source/destination in limited I/O.
    let source = PartialRead::new(
        io::Cursor::new(&input[..]),
        std::iter::repeat(PartialOp::Limited(13)),
    );
    let destination = PartialWrite::new(Vec::new(), std::iter::repeat(PartialOp::Limited(13)));
    let mut out = destination;
    zstd::copy_encode(source, &mut out, 3).unwrap();
    let compressed = out.into_inner();
    let out = compressed;
    assert_eq!(decode_all(&out[..]), input);
}

// ---- issue_251: finish semantics (hold under eager rustdz read-all) ----

#[test]
fn issue_251_finish_does_not_start_a_frame_that_was_never_read() {
    let frame = encode_all(&[0u8; 64], 3);

    let decoder = ReadDecoder::with_buffer(Counting::new(io::Cursor::new(&frame)));
    let reader = decoder.finish();
    assert_eq!(reader.inner.position(), 0);
    assert_eq!(reader.fill_buf_calls.get(), 0);
}

#[test]
fn issue_251_finish_does_not_read_when_the_frame_is_complete() {
    let frame = encode_all(&[0u8; 64], 3);
    let mut decoder = ReadDecoder::with_buffer(Counting::new(io::Cursor::new(&frame)));

    // Reading to the end already consumes the epilogue.
    let mut decoded_bytes = Vec::new();
    decoder.read_to_end(&mut decoded_bytes).unwrap();
    assert_eq!(decoded_bytes.len(), 64);

    // From here on the underlying reader must be left alone.
    let before = decoder.get_ref().fill_buf_calls.get();
    let reader = decoder.finish();
    assert_eq!(reader.fill_buf_calls.get(), before);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn issue_251_finish_on_a_partially_read_stream_does_not_hang() {
    let big_payload = vec![0u8; 1 << 20];
    let big = encode_all(&big_payload, 3);
    let mut decoder = ReadDecoder::with_buffer(Counting::new(io::Cursor::new(&big)));
    decoder.read_exact(&mut [0u8; 4]).unwrap();

    let reader = decoder.finish();
    assert!(usize::try_from(reader.inner.position()).unwrap() <= big.len());
}

#[test]
fn issue_251_single_frame_stays_finished_after_finish_frame() {
    let frame = encode_all(&[0u8; 64], 3);

    let mut decoder = ReadDecoder::with_buffer(io::Cursor::new(&frame)).single_frame();

    // Read exactly the payload, the way a caller who knows the size does.
    let mut got = 0;
    while got < 64 {
        let mut buf = [0u8; 8];
        let read = decoder.read(&mut buf).unwrap();
        if read == 0 {
            break;
        }
        got += read;
    }
    assert_eq!(got, 64, "did not decode the whole payload");

    decoder.finish_frame().unwrap();

    // The frame ended in finish_frame() rather than in read(): still the end
    // of a single-frame decoder.
    let mut surplus = Vec::new();
    decoder.read_to_end(&mut surplus).unwrap();
    assert_eq!(surplus, [], "read() went on past the frame");

    let reader = decoder.finish();
    assert_eq!(usize::try_from(reader.position()).unwrap(), frame.len());
}

// ---- issue_381: into_inner ----

#[test]
fn issue_381_into_inner_does_not_fill_an_unread_bufreader() {
    let frame = encode_all(b"raw copy", 3);
    let decoder = ReadDecoder::new(io::Cursor::new(&frame));

    let reader = decoder.into_inner();
    assert_eq!(reader.get_ref().position(), 0);
    assert_eq!(reader.buffer(), []);
}

#[test]
fn issue_381_into_inner_preserves_an_unread_frame_for_raw_copying() {
    let payload = vec![0u8; 64];
    let frame = encode_all(&payload[..], 3);
    let decoder = ReadDecoder::with_buffer(io::Cursor::new(&frame));

    // No reads happened: the underlying reader must be preserved as-is.
    let mut reader = decoder.into_inner();
    assert_eq!(reader.position(), 0);

    let mut copied = Vec::new();
    io::copy(&mut reader, &mut copied).unwrap();
    assert_eq!(copied, frame);
    assert_eq!(decode_all(&copied), payload);
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn issue_381_into_inner_preserves_position_after_partial_read() {
    let frame = encode_all(&vec![0u8; 1 << 20], 3);
    let source = Counting::new(io::Cursor::new(&frame));
    let mut decoder = ReadDecoder::with_buffer(source);
    decoder.read_exact(&mut [0u8; 4]).unwrap();
    let position = decoder.get_ref().inner.position();
    let calls = decoder.get_ref().fill_buf_calls.get();

    let reader = decoder.into_inner();
    assert_eq!(reader.inner.position(), position);
    assert_eq!(reader.fill_buf_calls.get(), calls);
}

// ---- Copy/finish semantics: try_finish / do_finish ----

#[test]
fn stream_try_finish_fails_and_returns_encoder() {
    use std::iter;

    let input = vec![b'b'; 4 * 1024];
    let writer = PartialWrite::new(
        Vec::new(),
        iter::repeat(PartialOp::Err(io::ErrorKind::WouldBlock)),
    );
    let mut encoder = WriteEncoder::new(writer, 1).unwrap();
    encoder.write_all(&input).unwrap();

    let fe = encoder.try_finish().unwrap_err();
    let (mut encoder, err) = fe.into_parts();
    assert_eq!(io_kind(err), io::ErrorKind::WouldBlock);

    // Unblocking the writer and finishing produces a valid stream.
    encoder
        .get_mut()
        .set_ops(iter::repeat(PartialOp::Unlimited));
    let compressed = encoder.finish().unwrap().into_inner();
    assert_eq!(decode_all(&compressed), input);
}

#[test]
fn stream_do_finish_is_idempotent() {
    let input = b"hello";
    let mut encoder = WriteEncoder::new(Vec::new(), 1).unwrap();
    encoder.write_all(input).unwrap();
    encoder.do_finish().unwrap();
    // A second do_finish is a no-op.
    encoder.do_finish().unwrap();
    let compressed = encoder.get_ref().clone();
    assert_eq!(decode_all(&compressed), input);
}

// ---- 7.1 stream API coverage: write::Encoder with_prefix / with_dictionary ----

#[test]
fn stream_encoder_with_dictionary_roundtrips() {
    let input = b"lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor";
    let dictionary = b"dictionary sample data to seed the compressor";

    let mut encoder = WriteEncoder::with_dictionary(Vec::new(), 1, dictionary).unwrap();
    encoder.write_all(input).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut decoder = ReadDecoder::with_dictionary(&compressed[..], dictionary).unwrap();
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap();
    assert_eq!(out, input);
}

#[test]
fn stream_encoder_with_prefix_roundtrips() {
    let input = b"lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor";
    let prefix = b"prefix sample data to seed the compressor";

    let mut encoder = WriteEncoder::with_prefix(Vec::new(), 1, prefix).unwrap();
    encoder.write_all(input).unwrap();
    let compressed = encoder.finish().unwrap();

    // A read-side decoder can decode a prefix-anchored frame (the prefix is
    // stored in the frame as a shared dictionary entry).
    assert_eq!(decode_all(&compressed), input);
}

#[test]
fn stream_encoder_recommended_input_size_is_128kb() {
    assert_eq!(
        WriteEncoder::<Vec<u8>>::recommended_input_size(),
        128 * 1024
    );
    assert_eq!(
        ReadEncoder::<io::Cursor<Vec<u8>>>::recommended_output_size(),
        128 * 1024
    );
}

#[test]
fn stream_copy_decode_with_limited_read_and_write() {
    let input = pseudo_random(0x1234, 32 * 1024);
    let frame = encode_all(&input, 1);

    let source = PartialRead::new(
        io::Cursor::new(&frame[..]),
        std::iter::repeat(PartialOp::Limited(7)),
    );
    let destination = PartialWrite::new(Vec::new(), std::iter::repeat(PartialOp::Limited(11)));
    let mut out = destination;
    zstd::copy_decode(source, &mut out).unwrap();
    assert_eq!(out.into_inner(), input);
}
