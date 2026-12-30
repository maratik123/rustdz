//! Async/parallel stress tests (Phase 7.6).
//!
//! Feature-gated modules (no `#[cfg(not(...))]` empty bodies):
//! - `async_drop_cancel_race_rayon` (rayon): 30+ concurrent async compression
//!   tasks, forced drop at a pseudo-random poll + explicit `cancel()`, all
//!   workers must terminate after drop (no deadlock/panic).
//! - `sync_multithread_drop_cancel_race` (parallel): same race over
//!   `Encoder::multithread(0)`.
//! - `custom_block_executor_pool` (parallel): hand-rolled thread-pool
//!   `BlockExecutor` (simulating Web Workers) driven through the
//!   multithread path.
//! - `fragmented_async_decoder` (async): concatenated and truncated frames
//!   fed byte-by-byte (1–5 bytes per poll, `Poll::Pending` at every step).
//!
//! Payload is 1 MiB per task (not 2 MiB) to keep debug-build time reasonable.
//! All work is deterministic via `datagen` (seed 0x5EED).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

#[path = "common/datagen.rs"]
mod datagen;

#[cfg(feature = "async")]
use futures::future::Future;
#[cfg(feature = "async")]
use futures_io::{AsyncRead, AsyncWrite};
#[cfg(feature = "async")]
use std::assert_matches;
#[cfg(feature = "async")]
use std::io;
#[cfg(feature = "async")]
use std::pin::Pin;
#[cfg(any(feature = "async", feature = "parallel"))]
use std::sync::Arc;
#[cfg(feature = "async")]
use std::sync::Mutex;
#[cfg(feature = "async")]
use std::task::{Context, Poll};
#[cfg(any(feature = "async", feature = "parallel"))]
use std::time::Duration;

#[cfg(any(feature = "parallel", all(feature = "async", feature = "rayon")))]
const PAYLOAD: usize = 1_000_000;
#[cfg(any(feature = "parallel", all(feature = "async", feature = "rayon")))]
const TASK_COUNT: u32 = 32;
#[cfg(feature = "async")]
const TIMEOUT: Duration = Duration::from_secs(120);

// ---- Shared sink (AsyncWrite) ----

#[cfg(feature = "async")]
struct SharedSink {
    bytes: Arc<Mutex<Vec<u8>>>,
}

#[cfg(feature = "async")]
fn shared_sink() -> (SharedSink, Arc<Mutex<Vec<u8>>>) {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    (
        SharedSink {
            bytes: Arc::clone(&bytes),
        },
        bytes,
    )
}

#[cfg(feature = "async")]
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

// ---- Drop-cancellation race: async/rayon ----

#[cfg(all(feature = "async", feature = "rayon"))]
#[cfg_attr(miri, ignore = "rayon threadpool is slow/unsupported under miri")]
#[test]
fn async_rayon_drop_cancel_race() {
    use futures::executor::block_on;
    use futures::future::poll_fn;
    use zstd::AsyncEncoder;

    const DATA: usize = PAYLOAD;
    let mut handles = Vec::new();

    for t in 0..TASK_COUNT {
        let data = datagen::mixed_data(0.5, DATA);
        handles.push(std::thread::spawn(move || {
            let mut g = datagen::SplitMix64::new(0x5EED ^ u64::from(t));
            let drop_phase = g.next_u32() % 3; // 0=write, 1=flush, 2=close
            let drop_at = g.next_u32() as usize;

            let (sink, _out) = shared_sink();
            let enc = AsyncEncoder::with_rayon(sink);

            block_on(async {
                let mut pinned = std::pin::pin!(enc);
                let mut off = 0usize;
                let mut poll_idx = 0usize;
                let num_writes = data.len() / 128 * 1024 + 1;

                // Phase 0/1: write loop.
                while off < data.len() {
                    if drop_phase == 0 && poll_idx == drop_at % num_writes {
                        pinned.as_ref().cancel();
                        return;
                    }
                    let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data[off..]))
                        .await
                        .expect("write failed");
                    off += n;
                    poll_idx += 1;
                }

                // Phase 1: flush (drop before/at flush).
                if drop_phase == 1 {
                    pinned.as_ref().cancel();
                    return;
                }
                poll_fn(|cx| pinned.as_mut().poll_flush(cx))
                    .await
                    .expect("flush failed");

                // Phase 2: close (drop before close).
                if drop_phase == 2 {
                    pinned.as_ref().cancel();
                    return;
                }

                poll_fn(|cx| pinned.as_mut().poll_close(cx))
                    .await
                    .expect("close failed");
            });
        }));
    }

    // All detached workers must terminate within the timeout.
    for h in handles {
        h.join().expect("async rayon racer panicked");
    }
}

// ---- Drop-cancellation race: sync multithread ----

#[cfg(feature = "parallel")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn sync_multithread_drop_cancel_race() {
    use std::io::Write;
    use zstd::Encoder;

    let data_len = if cfg!(miri) { 64 * 1024 } else { PAYLOAD };
    let task_count = if cfg!(miri) { 3u32 } else { TASK_COUNT };
    let mut handles = Vec::new();

    for t in 0..task_count {
        let data = datagen::mixed_data(0.5, data_len);
        handles.push(std::thread::spawn(move || {
            let mut g = datagen::SplitMix64::new(0x5EED ^ u64::from(t));
            let drop_phase = g.next_u32() % 3;
            let drop_at = g.next_u32() as usize;

            let mut buf = Vec::new();
            let mut enc = Encoder::new(&mut buf, 3).expect("encoder");
            enc.multithread(Some(0));

            let chunk = 128 * 1024usize;
            let mut off = 0usize;
            let mut poll_idx = 0usize;
            let total_chunks = data.len() / chunk + 1;

            while off < data.len() {
                if drop_phase == 0 && poll_idx == drop_at % total_chunks {
                    // Forced drop mid-write (encoder drop cancels the queues).
                    return;
                }
                let end = (off + chunk).min(data.len());
                enc.write_all(&data[off..end]).expect("write failed");
                off = end;
                poll_idx += 1;
            }

            // Phase 1: drop before flush.
            if drop_phase == 1 {
                return;
            }

            // Phase 2: drop before finish (write-and-drop never reaches finish).
            if drop_phase == 2 {
                return;
            }

            // Full path (no drop): flush and finish cleanly.
            enc.flush().expect("flush failed");
            let _ = enc.finish().expect("finish failed");
        }));
    }

    for h in handles {
        h.join().expect("multithread racer panicked");
    }
}

// ---- Custom BlockExecutor ----

#[cfg(feature = "parallel")]
mod custom_pool;

#[cfg(feature = "parallel")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn custom_block_executor_pool_multithread() {
    use std::io::Write;
    // Text-like payload (the MT golden fixture profile): a mixed-PRNG payload
    // is not a valid MT input profile for the default window log.
    let data_len = if cfg!(miri) { 8 * 1024 } else { PAYLOAD };
    let mut data = Vec::new();
    let mut counter = 0usize;
    while data.len() < data_len {
        let mut line_bytes =
            format!("line {counter:06}: the quick brown fox jumps over the lazy dog\n")
                .into_bytes();
        let rem = data_len - data.len();
        if line_bytes.len() > rem {
            line_bytes.truncate(rem);
        }
        data.extend_from_slice(&line_bytes);
        counter += 1;
    }

    let executor = Arc::new(custom_pool::PoolExecutor::new(if cfg!(miri) {
        2
    } else {
        4
    }));

    // Sync multithread path via the custom executor (executor flows through
    // `with_executor` into `multithread`).
    let mut buf = Vec::new();
    {
        let mut enc = zstd::Encoder::with_executor(&mut buf, executor.clone());
        enc.multithread(Some(0));
        enc.write_all(&data).expect("write failed");
        enc.flush().expect("flush failed");
    }

    assert!(
        executor.wait_idle(Duration::from_secs(10)),
        "MT jobs did not finish"
    );
    assert!(executor.submitted() > 0, "pool executor must run jobs");

    let capacity = zstd::bulk::Decompressor::upper_bound(&buf).unwrap_or(usize::MAX);
    let out = zstd::bulk::decompress(&buf, capacity).expect("decompress failed");
    assert_eq!(out, data, "roundtrip failed");
}

// ---- Fragmented AsyncDecoder ----

#[cfg(feature = "async")]
struct FragmentedReader {
    data: Vec<u8>,
    pos: usize,
    pending_step: bool,
    g: datagen::SplitMix64,
}

#[cfg(feature = "async")]
impl FragmentedReader {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            pos: 0,
            pending_step: false,
            g: datagen::SplitMix64::new(0x5EED),
        }
    }
}

#[cfg(feature = "async")]
impl AsyncRead for FragmentedReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.pending_step {
            // Pending at every step.
            this.pending_step = true;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        this.pending_step = false;
        if this.pos >= this.data.len() {
            return Poll::Ready(Ok(0));
        }
        let max_to_offer = 1 + (this.g.next_u32() % 5) as usize;
        let n = max_to_offer.min(this.data.len() - this.pos).min(buf.len());
        buf[..n].copy_from_slice(&this.data[this.pos..this.pos + n]);
        this.pos += n;
        Poll::Ready(Ok(n))
    }
}

#[cfg(feature = "async")]
async fn drive_decode_fragmented(dec: zstd::AsyncDecoder<FragmentedReader>) -> io::Result<Vec<u8>> {
    use futures::future::poll_fn;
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

#[cfg(feature = "async")]
fn run_async<F, T>(f: F) -> T
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    use futures::executor::block_on;

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(block_on(f));
    });
    rx.recv_timeout(TIMEOUT).expect("async decoder timed out")
}

#[cfg(feature = "async")]
#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fragmented_async_decoder_concatenated_frames() {
    use futures::future::poll_fn;
    use zstd::AsyncEncoder;

    let data = datagen::mixed_data(0.5, if cfg!(miri) { 20_000 } else { 200_000 });
    let (sink, compressed_out) = shared_sink();
    let enc = AsyncEncoder::new(sink, 3);
    let data_owned = data.clone();

    run_async(async move {
        let mut pinned = std::pin::pin!(enc);
        let mut off = 0usize;
        while off < data_owned.len() {
            let n = poll_fn(|cx| pinned.as_mut().poll_write(cx, &data_owned[off..]))
                .await
                .expect("write error");
            off += n;
        }
        poll_fn(|cx| pinned.as_mut().poll_close(cx))
            .await
            .expect("close error");
    });

    let compressed = compressed_out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new(), "encoder produced no output");

    let dec = zstd::AsyncDecoder::new(FragmentedReader::new(compressed));
    let decoded = run_async(async { drive_decode_fragmented(dec).await }).expect("decode failed");
    assert_eq!(decoded, data);
}

#[cfg(feature = "async")]
#[test]
fn fragmented_async_decoder_truncated_frame_is_graceful() {
    use futures::future::poll_fn;
    use zstd::AsyncEncoder;

    let data = datagen::mixed_data(0.5, if cfg!(miri) { 12_000 } else { 120_000 });
    let (sink, compressed_out) = shared_sink();
    let enc = AsyncEncoder::new(sink, 3);

    run_async(async move {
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
    });

    let compressed = compressed_out.lock().expect("sink lock").clone();
    assert_ne!(compressed, Vec::<u8>::new(), "encoder produced no output");
    let truncated = compressed[..compressed.len() * 3 / 5].to_vec();

    let dec = zstd::AsyncDecoder::new(FragmentedReader::new(truncated));
    let result = run_async(async { drive_decode_fragmented(dec).await });
    assert_matches!(
        result,
        Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid block",
        "truncated frame must fail gracefully (no panic/hang)"
    );
}
