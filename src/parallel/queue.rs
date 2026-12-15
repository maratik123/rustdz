#![allow(dead_code, reason = "primitives wired into Encoder in 6.5/6.6")]
//! Job-slot ring buffer: non-blocking transport of compressed chunks
//! between workers and the consumer (Phase 6.4).

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use atomic_waker::AtomicWaker;

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::parallel::SharedExecutor;

/// Compressed chunk payload handed from a worker to the consumer.
pub(crate) type CompressedChunk = Vec<u8>;

const FREE: u8 = 0;
const IN_PROGRESS: u8 = 1;
const READY: u8 = 2;

/// One ring slot: a state machine (`FREE` -> `IN_PROGRESS` -> `READY` -> `FREE`).
pub(crate) struct JobSlot {
    state: AtomicU8,
    data: Mutex<Option<Result<CompressedChunk, Error>>>,
    ready_waker: AtomicWaker,
    sync_waiter: Mutex<Option<std::thread::Thread>>,
}

impl JobSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(FREE),
            data: Mutex::new(None),
            ready_waker: AtomicWaker::new(),
            sync_waiter: Mutex::new(None),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Ring buffer of `num_threads * 2` slots.
///
/// Producer claims a free slot (`submit`), a worker fills it and the consumer
/// takes the result (`wait_ready_sync`/`release_slot`). All methods take an
/// explicit slot index; the caller owns the head/tail bookkeeping.
pub(crate) struct RingBuffer {
    slots: Vec<Arc<JobSlot>>,
    head: AtomicUsize,
    tail: AtomicUsize,
    free_slot_waker: AtomicWaker,
    free_slot_sync: Mutex<Option<std::thread::Thread>>,
    cancel_flag: Arc<CancelFlag>,
    executor: SharedExecutor,
}

impl RingBuffer {
    /// Creates a ring buffer with `num_threads * 2` slots (default cancellation
    /// flag).
    pub(crate) fn new(executor: SharedExecutor) -> Self {
        Self::with_cancel_flag(executor, Arc::new(CancelFlag::new()))
    }

    /// Creates a ring buffer with a caller-provided cancellation flag.
    pub(crate) fn with_cancel_flag(executor: SharedExecutor, cancel_flag: Arc<CancelFlag>) -> Self {
        let num_threads =
            std::thread::available_parallelism().map_or(1, std::num::NonZero::<usize>::get);
        let n = num_threads * 2;
        Self {
            slots: (0..n).map(|_| Arc::new(JobSlot::new())).collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            free_slot_waker: AtomicWaker::new(),
            free_slot_sync: Mutex::new(None),
            cancel_flag,
            executor,
        }
    }

    /// Number of slots.
    pub(crate) const fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// The shared cancellation flag, reachable for Drop/consumers.
    pub(crate) const fn cancel_flag(&self) -> &Arc<CancelFlag> {
        &self.cancel_flag
    }

    /// Claim a free slot (state `FREE` -> `IN_PROGRESS`). Returns `Some(index)`
    /// when a slot was claimed, or `None` when every slot is in use.
    fn claim_free_slot(&self) -> Option<usize> {
        let n = self.slots.len();
        let start = self.head.load(Ordering::Relaxed);
        for i in 0..n {
            let idx = (start + i) % n;
            let slot = &self.slots[idx];
            if slot
                .state
                .compare_exchange(FREE, IN_PROGRESS, Ordering::Acquire, Ordering::Acquire)
                .is_ok()
            {
                *lock(&slot.data) = None;
                self.head.store((idx + 1) % n, Ordering::Relaxed);
                return Some(idx);
            }
        }
        None
    }

    /// Wait (synchronously) for a free slot and claim it.
    pub(crate) fn wait_free_slot_sync(&self) -> usize {
        loop {
            if let Some(idx) = self.claim_free_slot() {
                *lock(&self.free_slot_sync) = None;
                return idx;
            }
            *lock(&self.free_slot_sync) = Some(std::thread::current());
            if let Some(idx) = self.claim_free_slot() {
                *lock(&self.free_slot_sync) = None;
                return idx;
            }
            std::thread::park();
        }
    }

    /// Submit `job` to the executor on a claimed free slot. Returns the slot index.
    ///
    /// The worker checks the cancellation flag before running `job`, writes the
    /// result into the slot, marks it READY and wakes the consumer.
    pub(crate) fn submit(
        &self,
        job: impl FnOnce() -> Result<CompressedChunk, Error> + Send + Sync + 'static,
    ) -> usize {
        let idx = self.wait_free_slot_sync();
        self.dispatch(idx, job);
        idx
    }

    /// Submit a job and return its result (sync consumer).
    pub(crate) fn submit_and_wait(
        &self,
        job: impl FnOnce() -> Result<CompressedChunk, Error> + Send + Sync + 'static,
    ) -> Result<CompressedChunk, Error> {
        let idx = self.submit(job);
        let result = self.wait_ready_sync(idx);
        self.release_slot(idx);
        result
    }

    /// Clone `slot` and run `job` on the executor; on completion write the
    /// result into the slot, set state READY (Release) and wake the consumer.
    pub(crate) fn dispatch(
        &self,
        idx: usize,
        job: impl FnOnce() -> Result<CompressedChunk, Error> + Send + Sync + 'static,
    ) {
        let slot = Arc::clone(&self.slots[idx]);
        let cancel = Arc::clone(&self.cancel_flag);
        let executor = Arc::clone(&self.executor);
        executor.execute(Box::new(move || {
            let result = if cancel.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                job()
            };
            *lock(&slot.data) = Some(result);
            slot.state.store(READY, Ordering::Release);
            slot.ready_waker.wake();
            let waiter = lock(&slot.sync_waiter).take();
            if let Some(t) = waiter {
                t.unpark();
            }
        }));
    }

    /// Wait (synchronously) for slot `idx` to become READY and take its result.
    pub(crate) fn wait_ready_sync(&self, idx: usize) -> Result<CompressedChunk, Error> {
        let slot = &self.slots[idx];
        loop {
            if slot.state.load(Ordering::Acquire) == READY {
                let mut guard = lock(&slot.data);
                if let Some(result) = guard.take() {
                    return result;
                }
                return Err(Error::InvalidState);
            }
            *lock(&slot.sync_waiter) = Some(std::thread::current());
            if slot.state.load(Ordering::Acquire) == READY {
                let mut guard = lock(&slot.data);
                if let Some(result) = guard.take() {
                    return result;
                }
                return Err(Error::InvalidState);
            }
            std::thread::park();
        }
    }

    /// Free slot `idx` (after taking the result) and wake a parked producer.
    pub(crate) fn release_slot(&self, idx: usize) {
        let slot = &self.slots[idx];
        *lock(&slot.data) = None;
        slot.state.store(FREE, Ordering::Release);
        self.free_slot_waker.wake();
        let waiter = lock(&self.free_slot_sync).take();
        if let Some(t) = waiter {
            t.unpark();
        }
    }

    #[cfg(feature = "async")]
    pub(crate) fn poll_free_slot(&self, cx: &std::task::Context<'_>) -> std::task::Poll<usize> {
        if let Some(idx) = self.claim_free_slot() {
            return std::task::Poll::Ready(idx);
        }
        self.free_slot_waker.register(cx.waker());
        if let Some(idx) = self.claim_free_slot() {
            return std::task::Poll::Ready(idx);
        }
        std::task::Poll::Pending
    }

    #[cfg(feature = "async")]
    pub(crate) fn poll_submit(
        &self,
        cx: &std::task::Context<'_>,
        job: impl FnOnce() -> Result<CompressedChunk, Error> + Send + Sync + 'static,
    ) -> std::task::Poll<usize> {
        let idx = match self.poll_free_slot(cx) {
            std::task::Poll::Ready(idx) => idx,
            std::task::Poll::Pending => return std::task::Poll::Pending,
        };
        self.dispatch(idx, job);
        std::task::Poll::Ready(idx)
    }

    #[cfg(feature = "async")]
    pub(crate) fn poll_ready(
        &self,
        idx: usize,
        cx: &std::task::Context<'_>,
    ) -> std::task::Poll<Result<CompressedChunk, Error>> {
        let slot = &self.slots[idx];
        if slot.state.load(Ordering::Acquire) == READY {
            let mut guard = lock(&slot.data);
            if let Some(result) = guard.take() {
                return std::task::Poll::Ready(result);
            }
            return std::task::Poll::Ready(Err(Error::InvalidState));
        }
        slot.ready_waker.register(cx.waker());
        if slot.state.load(Ordering::Acquire) == READY {
            let mut guard = lock(&slot.data);
            if let Some(result) = guard.take() {
                return std::task::Poll::Ready(result);
            }
            return std::task::Poll::Ready(Err(Error::InvalidState));
        }
        std::task::Poll::Pending
    }
}

impl Drop for RingBuffer {
    fn drop(&mut self) {
        self.cancel_flag.store_cancelled();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parallel::SequentialExecutor;
    use std::sync::{Arc, Mutex};

    fn seq_ring() -> RingBuffer {
        RingBuffer::new(Arc::new(SequentialExecutor))
    }

    #[test]
    fn capacity_is_two_times_num_threads() {
        let n = std::thread::available_parallelism().map_or(1, std::num::NonZero::<usize>::get) * 2;
        let ring = seq_ring();
        assert_eq!(ring.capacity(), n);
    }

    #[test]
    fn producer_acquires_free_slot_fast_path() {
        let ring = seq_ring();
        // Sequential executor completes inline, but slots start FREE.
        let idx = ring.wait_free_slot_sync();
        assert!(idx < ring.capacity());
    }

    #[test]
    fn submit_runs_job_and_consumer_gets_result() {
        let ring = seq_ring();
        let result = ring.submit_and_wait(|| Ok(vec![1u8, 2, 3]));
        assert_eq!(result.unwrap(), vec![1u8, 2, 3]);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn producer_waits_when_all_slots_in_use() {
        let ring = seq_ring();
        let cap = ring.capacity();
        let arrived = Arc::new(Mutex::new(Vec::new()));
        // Take all slots in IN_PROGRESS by claiming them without jobs.
        let mut claimed = Vec::new();
        for _ in 0..cap {
            claimed.push(ring.wait_free_slot_sync());
        }
        // Now the pool is exhausted; a spawned thread must park until release.
        let ring2 = RingBuffer::new(Arc::new(SequentialExecutor));
        let ring2_cap = ring2.capacity();
        let _ = ring2_cap;
        let arrived_clone = Arc::clone(&arrived);
        // Simulate producer waiting on `ring` (shared? no — ring is not Send 'static; use scoped thread)
        std::thread::scope(|s| {
            s.spawn(|| {
                // This blocks until we release a slot from the main thread.
                let idx = ring.wait_free_slot_sync();
                arrived_clone.lock().expect("lock").push(idx);
            });
            // Release one slot after a short delay.
            std::thread::sleep(std::time::Duration::from_millis(50));
            ring.release_slot(claimed[0]);
        });
        assert_eq!(arrived.lock().expect("lock").len(), 1);
    }

    #[test]
    fn drop_sets_cancel_flag() {
        let ring = seq_ring();
        let flag = Arc::clone(ring.cancel_flag());
        drop(ring);
        assert!(flag.is_cancelled());
    }

    #[test]
    fn dispatch_cancels_job_and_reports_error() {
        let flag = Arc::new(CancelFlag::new());
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&flag));
        flag.store_cancelled();
        let result = ring.submit_and_wait(|| Ok(vec![0u8]));
        assert!(matches!(result, Err(Error::Cancelled)));
    }
}
