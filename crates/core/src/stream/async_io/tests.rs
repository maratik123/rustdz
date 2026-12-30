#[cfg(feature = "parallel")]
use super::JOB_SIZE;
use super::decoder::{AsyncDecoder, DecoderFinish};
#[cfg(feature = "parallel")]
use super::dispatch::drain_ready_slots;
use super::encoder::{AsyncEncoder, EncoderState, drain_pending};
#[cfg(feature = "parallel")]
use crate::error::Error;
#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;
#[cfg(feature = "parallel")]
use crate::parallel::{BlockExecutor, SequentialExecutor};
use futures_io::{AsyncRead, AsyncWrite};
#[cfg(feature = "parallel")]
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
#[cfg(feature = "parallel")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Waker;
use std::task::{Context, Poll};

enum TestWriterKind {
    Fixed,
    Error(&'static str),
    Zero,
    Pending,
    FlushError(&'static str),
}

struct TestWriter {
    kind: TestWriterKind,
}

impl TestWriter {
    fn fixed() -> Self {
        Self {
            kind: TestWriterKind::Fixed,
        }
    }

    fn error(msg: &'static str) -> Self {
        Self {
            kind: TestWriterKind::Error(msg),
        }
    }

    fn zero() -> Self {
        Self {
            kind: TestWriterKind::Zero,
        }
    }

    fn pending() -> Self {
        Self {
            kind: TestWriterKind::Pending,
        }
    }

    fn flush_error(msg: &'static str) -> Self {
        Self {
            kind: TestWriterKind::FlushError(msg),
        }
    }
}

fn ready_ok() -> Poll<io::Result<()>> {
    Poll::Ready(Ok(()))
}

impl AsyncWrite for TestWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.kind {
            TestWriterKind::Fixed | TestWriterKind::FlushError(_) => Poll::Ready(Ok(buf.len())),
            TestWriterKind::Error(msg) => Poll::Ready(Err(io::Error::other(msg))),
            TestWriterKind::Zero => Poll::Ready(Ok(0)),
            TestWriterKind::Pending => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.kind {
            TestWriterKind::FlushError(msg) => Poll::Ready(Err(io::Error::other(msg))),
            _ => Poll::Ready(Ok(())),
        }
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready_ok()
    }
}

#[cfg(feature = "parallel")]
struct ParkedExecutor {
    release: Arc<AtomicBool>,
}
#[cfg(feature = "parallel")]
impl BlockExecutor for ParkedExecutor {
    fn execute(&self, job: Box<dyn FnOnce() + Send + Sync + 'static>) {
        let release = Arc::clone(&self.release);
        std::thread::spawn(move || {
            while !release.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            job();
        });
    }
}

struct PendingOnceReader {
    seen: Arc<AtomicUsize>,
}
impl AsyncRead for PendingOnceReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if self.seen.fetch_add(1, Ordering::SeqCst) == 0 {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(Ok(0))
    }
}

struct PartialPendingWriter {
    calls: usize,
    recorded: Vec<u8>,
}

impl AsyncWrite for PartialPendingWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.calls += 1;
        match this.calls {
            1 => {
                this.recorded.push(buf[0]);
                Poll::Ready(Ok(1))
            }
            2 => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            _ => {
                this.recorded.extend_from_slice(buf);
                Poll::Ready(Ok(buf.len()))
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready_ok()
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready_ok()
    }
}

#[derive(Clone, Copy)]
enum CloseMode {
    PendingThenReady,
    Error,
}

struct CloseWriter {
    close_calls: Arc<AtomicUsize>,
    mode: CloseMode,
}

impl AsyncWrite for CloseWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready_ok()
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.mode {
            CloseMode::PendingThenReady => {
                if self.close_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(Ok(()))
                }
            }
            CloseMode::Error => {
                self.close_calls.fetch_add(1, Ordering::SeqCst);
                Poll::Ready(Err(io::Error::other("close boom")))
            }
        }
    }
}

fn cx() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[cfg(feature = "parallel")]
fn test_queue() -> RingBuffer {
    RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::default())
}

/// Drains pending output for a test: with `parallel` a fresh queue is
/// supplied (drain only releases a recorded slot), without it there is no
/// queue to pass.
#[cfg(feature = "parallel")]
fn test_drain_pending<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    let queue = test_queue();
    drain_pending(inner, state, &queue, cx)
}

#[cfg(not(feature = "parallel"))]
fn test_drain_pending<W: AsyncWrite>(
    inner: Pin<&mut W>,
    state: &mut EncoderState,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    drain_pending(inner, state, cx)
}

#[test]
fn drain_pending_err_returned() {
    let mut writer = TestWriter::error("writer boom");
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let r = test_drain_pending(Pin::new(&mut writer), &mut state, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "writer boom");
    assert_eq!(state.output_pending, vec![1, 2, 3]);
}

#[test]
fn drain_pending_zero_bytes_is_write_zero() {
    let mut writer = TestWriter::zero();
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let r = test_drain_pending(Pin::new(&mut writer), &mut state, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.kind(), io::ErrorKind::WriteZero);
    assert_eq!(state.output_pending, vec![1, 2, 3]);
}

#[test]
fn drain_pending_partial_write_then_pending_advances() {
    let mut writer = PartialPendingWriter {
        calls: 0,
        recorded: Vec::new(),
    };
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let r = test_drain_pending(Pin::new(&mut writer), &mut state, &mut cx());
    assert!(matches!(r, Poll::Pending));
    assert_eq!(state.output_pending, vec![2, 3]);
    assert_eq!(writer.recorded, vec![1]);
    let r = test_drain_pending(Pin::new(&mut writer), &mut state, &mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(writer.recorded, vec![1, 2, 3]);
    assert_eq!(state.output_pending, []);
}

#[test]
fn drain_pending_pending_returns_pending() {
    let mut writer = TestWriter::pending();
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let r = test_drain_pending(Pin::new(&mut writer), &mut state, &mut cx());
    assert!(matches!(r, Poll::Pending));
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_pending_defers_write() {
    let queue = test_queue();
    let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::pending();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    assert!(matches!(r, Poll::Pending));
    assert_eq!(state.dispatched, VecDeque::<usize>::new());
    assert_eq!(state.output_pending, vec![1, 2, 3]);
    assert_eq!(state.out_slot, Some(idx));
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_inner_error_releases_slot() {
    let queue = test_queue();
    let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::error("writer boom");
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "writer boom");
    assert_eq!(state.dispatched, VecDeque::<usize>::new());
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_zero_bytes_is_write_zero() {
    let queue = test_queue();
    let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::zero();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.kind(), io::ErrorKind::WriteZero);
    assert_eq!(state.dispatched, VecDeque::<usize>::new());
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_happy_path_releases_slot() {
    let queue = test_queue();
    let idx = queue.submit(|| Ok(vec![1, 2, 3])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::fixed();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(state.dispatched, VecDeque::<usize>::new());
    assert_eq!(state.out_slot, None);
    assert!(queue.poll_free_slot(&cx()).is_ready());
}

#[cfg(feature = "parallel")]
#[test]
fn poll_write_pending_when_queue_full() {
    let release = Arc::new(AtomicBool::new(false));
    let executor = Arc::new(ParkedExecutor {
        release: Arc::clone(&release),
    });
    let mut enc = Box::pin(AsyncEncoder::with_executor(TestWriter::fixed(), executor));
    let capacity = enc.queue.capacity();
    let mut dispatched: VecDeque<usize> = VecDeque::new();
    for _ in 0..capacity {
        dispatched.push_back(enc.queue.submit(|| Ok(vec![0u8; 4])).expect("free slot"));
    }
    enc.state.dispatched = dispatched;
    let buf = vec![0u8; JOB_SIZE + 1];
    let r = enc.as_mut().poll_write(&mut cx(), &buf);
    assert!(matches!(r, Poll::Pending));
    release.store(true, Ordering::SeqCst);
}

#[cfg(feature = "parallel")]
#[test]
fn poll_write_drain_ready_slots_error_breaks() {
    let mut enc = Box::pin(AsyncEncoder::with_executor(
        TestWriter::error("writer boom"),
        Arc::new(SequentialExecutor),
    ));
    let capacity = enc.queue.capacity();
    let mut dispatched: VecDeque<usize> = VecDeque::new();
    for _ in 0..capacity {
        dispatched.push_back(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
    }
    enc.state.dispatched = dispatched;
    let buf = vec![0u8; JOB_SIZE + 1];
    let perr = enc.as_mut().poll_write(&mut cx(), &buf);
    let Poll::Ready(Err(e)) = perr else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "writer boom");
}

#[cfg(feature = "parallel")]
#[test]
fn poll_close_pending_when_jobs_parked() {
    let release = Arc::new(AtomicBool::new(false));
    let executor = Arc::new(ParkedExecutor {
        release: Arc::clone(&release),
    });
    let mut enc = Box::pin(AsyncEncoder::with_executor(TestWriter::fixed(), executor));
    let capacity = enc.queue.capacity();
    let mut dispatched: VecDeque<usize> = VecDeque::new();
    for _ in 0..capacity {
        dispatched.push_back(enc.queue.submit(|| Ok(vec![0u8; 4])).expect("free slot"));
    }
    enc.state.dispatched = dispatched;
    enc.state.buffered = vec![0u8; 3];
    let r = enc.as_mut().poll_close(&mut cx());
    assert!(matches!(r, Poll::Pending));
    release.store(true, Ordering::SeqCst);
}

#[cfg(feature = "parallel")]
#[test]
fn poll_close_drains_ready_slots_and_dispatches_final_chunk() {
    let mut enc = Box::pin(AsyncEncoder::with_executor(
        TestWriter::fixed(),
        Arc::new(SequentialExecutor),
    ));
    let capacity = enc.queue.capacity();
    let mut dispatched: VecDeque<usize> = VecDeque::new();
    for _ in 0..capacity {
        dispatched.push_back(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
    }
    enc.state.dispatched = dispatched;
    enc.state.buffered = vec![0u8; 3];
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
}

#[cfg(feature = "parallel")]
#[test]
fn poll_close_inner_write_error_returned() {
    let mut enc = Box::pin(AsyncEncoder::with_executor(
        TestWriter::error("writer boom"),
        Arc::new(SequentialExecutor),
    ));
    let capacity = enc.queue.capacity();
    let mut dispatched: VecDeque<usize> = VecDeque::new();
    for _ in 0..capacity {
        dispatched.push_back(enc.queue.submit(|| Ok(vec![1u8; 8])).expect("free slot"));
    }
    enc.state.dispatched = dispatched;
    enc.state.buffered = vec![0u8; 3];
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "writer boom");
}

#[test]
fn poll_close_already_finished_returns_ready() {
    let mut enc = Box::pin(AsyncEncoder::new(TestWriter::fixed(), 0));
    enc.state.finished = true;
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
}

#[test]
fn poll_close_pending_then_ready_retries_inner_close() {
    let close_calls = Arc::new(AtomicUsize::new(0));
    let mut enc = Box::pin(AsyncEncoder::new(
        CloseWriter {
            close_calls: Arc::clone(&close_calls),
            mode: CloseMode::PendingThenReady,
        },
        0,
    ));
    let r = enc.as_mut().poll_close(&mut cx());
    assert!(matches!(r, Poll::Pending));
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    assert!(!enc.state.finished);
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(close_calls.load(Ordering::SeqCst), 2);
    assert!(enc.state.finished);
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(close_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn poll_close_inner_close_error_propagates() {
    let close_calls = Arc::new(AtomicUsize::new(0));
    let mut enc = Box::pin(AsyncEncoder::new(
        CloseWriter {
            close_calls: Arc::clone(&close_calls),
            mode: CloseMode::Error,
        },
        0,
    ));
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "close boom");
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);
    assert!(!enc.state.finished);
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "close boom");
    assert_eq!(close_calls.load(Ordering::SeqCst), 2);
    assert!(!enc.state.finished);
}

#[test]
fn decoder_finish_pending_then_ready() {
    let reader = PendingOnceReader {
        seen: Arc::new(AtomicUsize::new(0)),
    };
    let mut finish = std::pin::pin!(DecoderFinish {
        encoder: AsyncDecoder::new(reader),
    });
    let r = finish.as_mut().poll(&mut cx());
    assert!(matches!(r, Poll::Pending));
    let r = finish.as_mut().poll(&mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
}

struct ErrorReader;
impl AsyncRead for ErrorReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::other("reader boom")))
    }
}

struct FixedReader {
    data: Vec<u8>,
    pos: usize,
}
impl AsyncRead for FixedReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.pos >= this.data.len() {
            return Poll::Ready(Ok(0));
        }
        let n = buf.len().min(this.data.len() - this.pos);
        buf[..n].copy_from_slice(&this.data[this.pos..this.pos + n]);
        this.pos += n;
        Poll::Ready(Ok(n))
    }
}

#[cfg(feature = "parallel")]
#[test]
fn drain_pending_releases_out_slot() {
    let queue = test_queue();
    let idx = queue.submit(|| Ok(vec![0u8; 4])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    state.output_pending = vec![1, 2, 3];
    state.out_slot = Some(idx);
    let mut writer = TestWriter::fixed();
    let r = drain_pending(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Ok(())) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(state.output_pending, Vec::<u8>::new());
    assert_eq!(state.out_slot, None);
    assert_eq!(state.dispatched, VecDeque::<usize>::new());
    assert!(queue.poll_free_slot(&cx()).is_ready());
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_queue_error_breaks() {
    let queue = test_queue();
    let idx = queue
        .submit(|| Err(Error::InvalidState))
        .expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::fixed();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_ne!(e.to_string(), "");
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_poll_ready_error_releases_slot() {
    let queue = test_queue();
    let capacity = queue.capacity();
    let first = queue
        .submit(|| Err(Error::InvalidState))
        .expect("free slot");
    let mut dispatched = VecDeque::from([first]);
    for _ in 1..capacity {
        dispatched.push_back(queue.submit(|| Ok(vec![1u8; 4])).expect("free slot"));
    }
    let mut state = EncoderState::new(0, None);
    state.dispatched = dispatched;
    let mut writer = TestWriter::fixed();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(e.to_string(), "invalid state");
    assert_eq!(state.dispatched.len(), capacity - 1);
    assert_ne!(state.dispatched.front(), Some(&first));
    assert!(queue.poll_free_slot(&cx()).is_ready());
}

#[cfg(feature = "parallel")]
#[test]
fn drain_ready_slots_pending_job_defers() {
    let release = Arc::new(AtomicBool::new(false));
    let executor = Arc::new(ParkedExecutor {
        release: Arc::clone(&release),
    });
    let queue = RingBuffer::with_cancel_flag(executor, Arc::default());
    let idx = queue.submit(|| Ok(vec![1u8; 4])).expect("free slot");
    let mut state = EncoderState::new(0, None);
    state.dispatched = vec![idx].into();
    let mut writer = TestWriter::fixed();
    let r = drain_ready_slots(Pin::new(&mut writer), &mut state, &queue, &mut cx());
    assert!(matches!(r, Poll::Pending));
    release.store(true, Ordering::SeqCst);
    let _ = queue.poll_ready(idx, &cx());
}

#[test]
fn poll_write_drain_pending_error_breaks() {
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let mut state = EncoderState::new(0, None);
    state.output_pending = vec![1, 2, 3];
    let mut inner = TestWriter::error("writer boom");
    let r = test_drain_pending(Pin::new(&mut inner), &mut state, &mut cx());
    assert!(matches!(r, Poll::Ready(Err(_))));
}

#[test]
fn poll_flush_error_returned() {
    let mut enc = std::pin::pin!(AsyncEncoder::new(TestWriter::flush_error("flush boom"), 0));
    let r = enc.as_mut().poll_flush(&mut cx());
    let Poll::Ready(Err(e)) = r else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "flush boom");
}

#[test]
fn poll_close_pending_via_drain_pending() {
    let mut enc = Box::pin(AsyncEncoder::new(TestWriter::pending(), 0));
    enc.state.output_pending = vec![1, 2, 3];
    let r = enc.as_mut().poll_close(&mut cx());
    assert!(matches!(r, Poll::Pending));
    enc.state.output_pending.clear();
}

#[cfg(feature = "parallel")]
#[test]
fn poll_close_drain_ready_error_returned() {
    let mut enc = Box::pin(AsyncEncoder::with_executor(
        TestWriter::error("writer boom"),
        Arc::new(SequentialExecutor),
    ));
    let idx = enc
        .queue
        .submit(|| Err(Error::InvalidState))
        .expect("free slot");
    enc.state.dispatched = vec![idx].into();
    let r = enc.as_mut().poll_close(&mut cx());
    let Poll::Ready(Err(_)) = r else {
        panic!("expected Ready(Err)")
    };
}

#[cfg(feature = "parallel")]
#[test]
fn finish_future_error_returned() {
    let mut enc = AsyncEncoder::with_executor(
        TestWriter::error("writer boom"),
        Arc::new(SequentialExecutor),
    );
    enc.state.buffered = vec![0u8; 4];
    let mut future = std::pin::pin!(enc.finish());
    let r = future.as_mut().poll(&mut cx());
    let Poll::Ready(Err(_)) = r else {
        panic!("expected Ready(Err)")
    };
}

#[test]
fn decoder_poll_read_error_reader() {
    let mut r = std::pin::pin!(AsyncDecoder::new(ErrorReader));
    let mut buf = [0u8; 16];
    let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
    let Poll::Ready(Err(e)) = resp else {
        panic!("expected Ready(Err)")
    };
    assert_eq!(e.to_string(), "reader boom");
}

#[test]
fn decoder_poll_read_invalid_input_error() {
    let reader = FixedReader {
        data: vec![0xde, 0xad, 0xbe, 0xef],
        pos: 0,
    };
    let mut r = std::pin::pin!(AsyncDecoder::new(reader));
    let mut buf = [0u8; 16];
    let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
    let Poll::Ready(Err(_)) = resp else {
        panic!("expected Ready(Err)")
    };
}

#[test]
fn decoder_poll_read_ok_then_eof() {
    let data = crate::compress::encode_frame(b"hello world", false, 3).unwrap();
    let reader = FixedReader { data, pos: 0 };
    let mut r = std::pin::pin!(AsyncDecoder::new(reader));
    let mut buf = [0u8; 64];
    let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
    let Poll::Ready(Ok(n)) = resp else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(&buf[..n], b"hello world");
    let resp = r.as_mut().poll_read(&mut cx(), &mut buf);
    let Poll::Ready(Ok(0)) = resp else {
        panic!("expected Ready(Ok(0))")
    };
}

#[test]
fn poll_write_drain_pending_pending_breaks() {
    let mut enc = Box::pin(AsyncEncoder::new(TestWriter::pending(), 0));
    enc.state.output_pending = vec![1, 2, 3];
    let buf = vec![0u8; 10];
    let r = enc.as_mut().poll_write(&mut cx(), &buf);
    assert!(matches!(r, Poll::Pending));
}

#[test]
fn poll_write_small_buf_accepted_without_drain() {
    let mut enc = std::pin::pin!(AsyncEncoder::new(TestWriter::fixed(), 0));
    let buf = vec![0u8; 10];
    let r = enc.as_mut().poll_write(&mut cx(), &buf);
    let Poll::Ready(Ok(n)) = r else {
        panic!("expected Ready(Ok)")
    };
    assert_eq!(n, 10);
}
