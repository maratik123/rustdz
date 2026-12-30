//! Async wrapper tests (Phase 6.5).
//!
//! Round-trips through `futures::executor::block_on` (no parallel feature),
//! with the `SequentialExecutor` (parallel feature), and via tokio
//! (multithreaded runtime + rayon executor + `tokio_util::compat`).
//!
//! Tests are wrapped in a timeout-guarded thread so a stalled encoder can
//! never hang the suite.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#![cfg(feature = "async")]

use std::assert_matches;
use std::future::Future;
use std::io;
use std::pin::Pin;
#[cfg(feature = "rayon")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures::executor::block_on;
use futures::future::poll_fn;
use futures_io::{AsyncRead, AsyncWrite};

use zstd::{AsyncDecoder, AsyncEncoder, CancelFlag, Error};

const INPUT_LEN: usize = 300_000;
const TIMEOUT: Duration = Duration::from_secs(30);

fn input() -> Vec<u8> {
    let text = b"the quick brown fox jumps over the lazy dog; ";
    let mut out = Vec::new();
    while out.len() < INPUT_LEN {
        out.extend_from_slice(text);
    }
    out.truncate(INPUT_LEN);
    out
}

// ---- Shared writer ----

struct SharedSink {
    bytes: Arc<Mutex<Vec<u8>>>,
}

fn shared_sink() -> (SharedSink, Arc<Mutex<Vec<u8>>>) {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    (
        SharedSink {
            bytes: Arc::clone(&bytes),
        },
        bytes,
    )
}

impl AsyncWrite for SharedSink {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.bytes.lock().expect("sink lock").extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

// Writer that reports `Pending` while a wall-clock deadline has not passed.
struct SlowWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
    wait: Duration,
    started: Instant,
}

impl SlowWriter {
    fn new(wait: Duration) -> (Self, Arc<Mutex<Vec<u8>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                bytes: Arc::clone(&bytes),
                wait,
                started: Instant::now(),
            },
            bytes,
        )
    }
}

impl AsyncWrite for SlowWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.started.elapsed() < this.wait {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        this.bytes.lock().expect("sink lock").extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

// ---- Shared reader ----

struct Reader {
    data: Vec<u8>,
    pos: usize,
}

impl AsyncRead for Reader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let remaining = &this.data[this.pos..];
        let n = buf.len().min(remaining.len());
        buf[..n].copy_from_slice(&remaining[..n]);
        this.pos += n;
        Poll::Ready(Ok(n))
    }
}

// ---- Helpers ----

async fn drive_encode<W: AsyncWrite>(enc: AsyncEncoder<W>, data: Vec<u8>) -> io::Result<()> {
    let mut pinned = std::pin::pin!(enc);
    let mut off = 0usize;
    while off < data.len() {
        let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..])).await?;
        off += n;
    }
    poll_fn(|cx| pinned.as_mut().poll_close(cx)).await
}

async fn drive_decode<R: AsyncRead>(dec: AsyncDecoder<R>) -> io::Result<Vec<u8>> {
    let mut pinned = std::pin::pin!(dec);
    let mut out = Vec::new();
    let mut buf = vec![0u8; 8192];
    loop {
        let n = poll_fn(|cx| pinned.as_mut().poll_read(cx, &mut buf)).await?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
    }
}

/// Runs a future on a worker thread so a stuck poll never hangs the test.
fn run_future<F, T>(f: F) -> F::Output
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(block_on(f));
    });
    rx.recv_timeout(TIMEOUT)
        .expect("async wrapper timed out — poll not driven to completion")
}

// ---- Tests ----

#[test]
fn futures_io_roundtrip_no_parallel() {
    let data = input();
    let (sink, out) = shared_sink();
    let enc = AsyncEncoder::new(sink, 3);
    let data_owned = data.clone();
    run_future(async move { drive_encode(enc, data_owned).await }).expect("encode failed");

    let compressed = out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new(), "encoder produced no output");

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let decoded = run_future(async { drive_decode(dec).await }).expect("decode failed");
    assert_eq!(decoded, data);
}

#[test]
fn futures_io_roundtrip_slow_writer_still_completes() {
    let data = input();
    let (writer, out) = SlowWriter::new(Duration::from_millis(30));
    let enc = AsyncEncoder::new(writer, 3);
    let data_owned = data.clone();
    run_future(async move { drive_encode(enc, data_owned).await }).expect("encode failed");

    let compressed = out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new());

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let decoded = run_future(async { drive_decode(dec).await }).expect("decode failed");
    assert_eq!(decoded, data);
}

#[cfg(feature = "parallel")]
#[test]
fn futures_io_roundtrip_sequential_executor() {
    use zstd::parallel::SequentialExecutor;

    let data = input();
    let (sink, out) = shared_sink();
    let enc = AsyncEncoder::with_executor(sink, Arc::new(SequentialExecutor));
    let data_owned = data.clone();
    run_future(async move { drive_encode(enc, data_owned).await }).expect("encode failed");

    let compressed = out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new());

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let decoded = run_future(async { drive_decode(dec).await }).expect("decode failed");
    assert_eq!(decoded, data);
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
#[test]
fn futures_io_roundtrip_rayon_executor_does_not_block() {
    let data = input();
    let (writer, out) = SlowWriter::new(Duration::from_millis(5));
    let enc = AsyncEncoder::with_rayon(writer);
    let data_owned = data.clone();
    run_future(async move { drive_encode(enc, data_owned).await }).expect("encode failed");

    let compressed = out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new());

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let decoded = run_future(async { drive_decode(dec).await }).expect("decode failed");
    assert_eq!(decoded, data);
}

#[test]
fn cancel_flag_stops_encode() {
    let flag = Arc::new(CancelFlag::default());
    let sink = SharedSink {
        bytes: Arc::new(Mutex::new(Vec::new())),
    };

    let enc = AsyncEncoder::with_cancel_flag(sink, Arc::clone(&flag));
    let data = input();

    // Cancel the flag before writing: the chunk encoding must fail with
    // `Cancelled` instead of producing output.
    flag.cancel();
    let result = run_future(async move {
        let data = data;
        let mut pinned = std::pin::pin!(enc);
        let mut off = 0usize;
        let mut err = None;
        while off < data.len() {
            match poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..])).await {
                Ok(n) => off += n,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        if err.is_none() {
            match poll_fn(|cx| pinned.as_mut().poll_close(cx)).await {
                Ok(()) => {}
                Err(e) => err = Some(e),
            }
        }
        err
    });

    assert!(result.is_some(), "must fail once cancelled");
    assert!(flag.is_cancelled());
}

#[cfg(feature = "rayon")]
struct TokioBufWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
}

#[cfg(feature = "rayon")]
impl tokio::io::AsyncWrite for TokioBufWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.bytes.lock().expect("sink lock").extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Deterministic, barely compressible data (~2 MiB): encoding takes
/// long enough that the runtime has many scheduling opportunities.
#[cfg(feature = "rayon")]
fn incompressible_input() -> Vec<u8> {
    let mut state: u32 = 0x1234_5678;
    let mut out = Vec::with_capacity(2 * 1024 * 1024);
    for _ in 0..2 * 1024 * 1024 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        out.push(state.to_le_bytes()[0]);
    }
    out
}

#[cfg(feature = "rayon")]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokio_compat_encoder_runs_on_runtime() {
    use tokio_util::compat::TokioAsyncWriteCompatExt as _;

    let data = incompressible_input();
    let out = Arc::new(Mutex::new(Vec::new()));
    let writer = TokioBufWriter {
        bytes: Arc::clone(&out),
    }
    .compat_write();
    let enc = AsyncEncoder::with_rayon(writer);

    let progress = Arc::new(AtomicUsize::new(0));
    let progress_clone = Arc::clone(&progress);
    let progress_task = tokio::spawn(async move {
        loop {
            progress_clone.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
        }
    });

    // Wait for the first tick before encoding, so the assertion measures
    // responsiveness *during* encoding, not initial task scheduling.
    let deadline = Instant::now() + Duration::from_secs(5);
    while progress.load(Ordering::Relaxed) == 0 {
        assert!(Instant::now() < deadline, "progress task did not start");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let baseline = progress.load(Ordering::Relaxed);

    tokio::time::timeout(Duration::from_secs(30), async {
        let mut pinned = std::pin::pin!(enc);
        let mut off = 0usize;
        while off < data.len() {
            let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..]))
                .await
                .expect("write error");
            off += n;
        }
        poll_fn(|cx| pinned.as_mut().poll_close(cx))
            .await
            .expect("close error");
    })
    .await
    .expect("tokio encode timed out");

    progress_task.abort();
    assert!(
        progress.load(Ordering::Relaxed) > baseline,
        "runtime must stay responsive while encoding"
    );

    let compressed = out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new());

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let decoded = drive_decode(dec).await.expect("decode failed");
    assert_eq!(decoded, data);
}

// ---- finish() futures and decoder poll error paths ----

// Writer whose poll_close reports an error.
struct FailingCloseWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl AsyncWrite for FailingCloseWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.bytes.lock().expect("sink lock").extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("close failed")))
    }
}

#[test]
fn async_finish_future_completes_and_writes_all_bytes() {
    let data = input();
    let (sink, out) = shared_sink();
    let mut enc = AsyncEncoder::new(sink, 3);
    let outcome = run_future(async move {
        let mut off = 0usize;
        {
            let mut pinned = Pin::new(&mut enc);
            while off < data.len() {
                let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..]))
                    .await
                    .map_err(Error::from)?;
                off += n;
            }
        }
        enc.finish().await
    });
    assert_matches!(outcome, Ok(()), "finish() returned error");

    let out = out.lock().expect("sink lock").clone();
    assert_ne!(out, Vec::<u8>::new(), "finish() wrote no output");
}

#[test]
fn async_finish_future_propagates_close_error() {
    let data = input();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let mut enc = AsyncEncoder::new(
        FailingCloseWriter {
            bytes: Arc::clone(&bytes),
        },
        3,
    );
    let outcome = run_future(async move {
        let mut off = 0usize;
        {
            let mut pinned = Pin::new(&mut enc);
            while off < data.len() {
                let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..]))
                    .await
                    .map_err(Error::from)?;
                off += n;
            }
        }
        enc.finish().await
    });
    assert_matches!(
        outcome,
        Err(Error::Io(ref inner))
            if inner.kind() == io::ErrorKind::Other && inner.to_string() == "close failed",
        "finish() must surface the writer close error"
    );
}

#[test]
fn decoder_finish_future_completes_and_returns_eof() {
    let data = input();
    let (sink, out) = shared_sink();
    let enc = AsyncEncoder::new(sink, 3);
    run_future(async move { drive_encode(enc, data).await }).expect("encode failed");

    let compressed = out.lock().expect("sink lock").clone();
    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let outcome = run_future(async { dec.finish().await });
    assert_matches!(outcome, Ok(()), "decoder finish() returned error");
}

#[test]
fn async_decoder_poll_read_error_path() {
    // Garbage input: decompress fails; drive_decode surfaces the error.
    let compressed = vec![0xFF, 0xFF, 0xFF, 0xFF];
    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let outcome = run_future(async { drive_decode(dec).await });
    assert_matches!(
        outcome,
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid frame header",
        "invalid input must surface a decode error"
    );
}

#[test]
fn decoder_finish_future_drains_without_error_on_clean_input() {
    let data = input();
    let (sink, out) = shared_sink();
    let enc = AsyncEncoder::new(sink, 3);
    run_future(async move { drive_encode(enc, data).await }).expect("encode failed");
    let compressed = out.lock().expect("sink lock").clone();

    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    // Drain via the future; must not return an error and must not leave decoding pending.
    let outcome = run_future(async { dec.finish().await });
    assert_matches!(outcome, Ok(()));
}

#[test]
fn decoder_finish_future_swallows_decode_error() {
    // Garbage input: DecoderFinish drains and discards the decoder even on error,
    // yielding Ok(()).
    let compressed = vec![0xFF, 0xFF, 0xFF, 0xFF];
    let dec = AsyncDecoder::new(Reader {
        data: compressed,
        pos: 0,
    });
    let outcome = run_future(async { dec.finish().await });
    assert_matches!(outcome, Ok(()), "DecoderFinish should discard the error");
}
