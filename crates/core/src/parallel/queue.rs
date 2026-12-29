//! Job-slot ring buffer: non-blocking transport of compressed chunks
//! between workers and the consumer (Phase 6.4).
//!
//! Each slot pools a reusable `CompressWorkspace` and output buffer so the
//! steady-state MT path performs no per-job heap allocations: jobs write
//! directly into the slot's buffers (cleared, not reallocated, before dispatch)
//! and the consumer reads the bytes through a guard without copying.

use std::ops::Deref;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use atomic_waker::AtomicWaker;

use crate::cancel::CancelFlag;
use crate::error::Error;
use crate::parallel::SharedExecutor;
use crate::workspace::CompressWorkspace;

#[repr(u8)]
enum SlotState {
    Free,
    InProgress,
    Ready,
}

impl From<SlotState> for u8 {
    fn from(state: SlotState) -> Self {
        state as Self
    }
}

/// Reusable buffers owned by one slot: cleared (capacity retained) before
/// each dispatch and after release.
struct SlotBuffers {
    workspace: CompressWorkspace,
    /// Concatenated block bytes of the job (scratch used by full-frame
    /// encoding; jobs that write blocks straight into `output` ignore it).
    blocks: Vec<u8>,
    output: Vec<u8>,
}

/// One ring slot: a state machine (`FREE` -> `IN_PROGRESS` -> `READY` -> `FREE`).
struct JobSlot {
    state: AtomicU8,
    /// Job error (`Some` exactly when the slot is READY).
    data: Mutex<Option<Result<(), Error>>>,
    buffers: Mutex<SlotBuffers>,
    ready_waker: AtomicWaker,
    sync_waiter: Mutex<Option<std::thread::Thread>>,
}

impl Default for JobSlot {
    fn default() -> Self {
        Self {
            state: AtomicU8::new(SlotState::Free.into()),
            data: Mutex::new(None),
            buffers: Mutex::new(SlotBuffers {
                workspace: CompressWorkspace::new(),
                blocks: Vec::new(),
                output: Vec::new(),
            }),
            ready_waker: AtomicWaker::new(),
            sync_waiter: Mutex::new(None),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Borrowed view of the slot's output bytes. Dropping it releases the borrow;
/// the slot itself is freed with [`RingBuffer::release_slot`].
pub(crate) struct SlotOutput<'a> {
    guard: MutexGuard<'a, SlotBuffers>,
}

impl Deref for SlotOutput<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.guard.output
    }
}

/// Clear a slot's pooled buffers, retaining capacity.
fn clear_slot_buffers(buffers: &mut SlotBuffers) {
    buffers.workspace.clear();
    buffers.blocks.clear();
    buffers.output.clear();
}

/// Clear the slot's pooled buffers and run the job against them.
fn clear_and_run(
    buffers: &mut SlotBuffers,
    job: impl FnOnce(&mut CompressWorkspace, &mut Vec<u8>, &mut Vec<u8>) -> Result<(), Error>,
) -> Result<(), Error> {
    clear_slot_buffers(buffers);
    job(
        &mut buffers.workspace,
        &mut buffers.blocks,
        &mut buffers.output,
    )
}

/// Publish the job result and wake a parked waiter.
fn finalize_slot(slot: &JobSlot, result: Result<(), Error>) {
    *lock(&slot.data) = Some(result);
    slot.state.store(SlotState::Ready.into(), Ordering::Release);
    slot.ready_waker.wake();
    let waiter = lock(&slot.sync_waiter).take();
    if let Some(t) = waiter {
        t.unpark();
    }
}

/// Returns `Some(Ok(guard))` / `Some(Err(..))` when the slot is Ready, else `None`.
fn ready_output(slot: &JobSlot) -> Option<Result<SlotOutput<'_>, Error>> {
    let r = take_ready_err(slot)?;
    Some(match r {
        Err(e) => Err(e),
        Ok(()) => Ok(SlotOutput {
            guard: lock(&slot.buffers),
        }),
    })
}

/// Take the slot's job error if the slot is READY. Returns `None` when the
/// slot is not ready yet.
fn take_ready_err(slot: &JobSlot) -> Option<Result<(), Error>> {
    if slot.state.load(Ordering::Acquire) != u8::from(SlotState::Ready) {
        return None;
    }
    let mut guard = lock(&slot.data);
    Some(guard.take().unwrap_or(Err(Error::InvalidState)))
}

/// Ring buffer of `num_threads * 2` slots.
///
/// Producer claims a free slot (`submit`), a worker fills it and the consumer
/// reads the bytes (`wait_ready_sync`/`release_slot`). All methods take an
/// explicit slot index; the caller owns the tail bookkeeping.
pub(crate) struct RingBuffer {
    slots: Vec<Arc<JobSlot>>,
    head: AtomicUsize,
    free_slot_waker: AtomicWaker,
    free_slot_sync: Mutex<Option<std::thread::Thread>>,
    cancel_flag: Arc<CancelFlag>,
    executor: SharedExecutor,
}

impl RingBuffer {
    /// Creates a ring buffer with `num_threads * 2` slots (default cancellation
    /// flag).
    #[cfg(test)]
    pub(crate) fn new(executor: SharedExecutor) -> Self {
        Self::with_cancel_flag(executor, Arc::default())
    }

    /// Creates a ring buffer with a caller-provided cancellation flag.
    pub(crate) fn with_cancel_flag(executor: SharedExecutor, cancel_flag: Arc<CancelFlag>) -> Self {
        let num_threads =
            std::thread::available_parallelism().map_or(1, std::num::NonZero::<usize>::get);
        let n = num_threads * 2;
        Self {
            slots: (0..n).map(|_| Arc::default()).collect(),
            head: AtomicUsize::new(0),
            free_slot_waker: AtomicWaker::new(),
            free_slot_sync: Mutex::new(None),
            cancel_flag,
            executor,
        }
    }

    /// Number of slots.
    #[cfg(test)]
    pub(crate) const fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// The shared cancellation flag, reachable for Drop/consumers.
    #[cfg(test)]
    pub(crate) const fn cancel_flag(&self) -> &Arc<CancelFlag> {
        &self.cancel_flag
    }

    /// Every slot is `Free` (test-only: pins that abandon released all
    /// dispatched handles, with no leaked `InProgress`/`Ready` slots).
    #[cfg(test)]
    pub(crate) fn all_slots_free(&self) -> bool {
        self.slots
            .iter()
            .all(|slot| slot.state.load(Ordering::Acquire) == u8::from(SlotState::Free))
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
                .compare_exchange(
                    SlotState::Free.into(),
                    SlotState::InProgress.into(),
                    Ordering::Acquire,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                *lock(&slot.data) = None;
                self.head.store((idx + 1) % n, Ordering::Relaxed);
                return Some(idx);
            }
        }
        None
    }

    /// Claim a free slot without waiting. Returns `None` exactly when every
    /// slot is in use (ring full); unlike [`Self::wait_free_slot_sync`], it
    /// does not consult the cancellation flag, so `None` here means "full",
    /// not "cancelled" (C `POOL_tryAdd` semantics).
    pub(crate) fn try_claim_free_slot(&self) -> Option<usize> {
        self.claim_free_slot()
    }

    /// Wait (synchronously) for a free slot and claim it. Returns `None` when
    /// the cancellation flag is set.
    ///
    /// The flag is cloned before the loop so the loop no longer dereferences
    /// the ring after it is dropped.
    pub(crate) fn wait_free_slot_sync(&self) -> Option<usize> {
        let cancel = Arc::clone(&self.cancel_flag);
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if let Some(idx) = self.claim_free_slot() {
                *lock(&self.free_slot_sync) = None;
                return Some(idx);
            }
            *lock(&self.free_slot_sync) = Some(std::thread::current());
            if let Some(idx) = self.claim_free_slot() {
                *lock(&self.free_slot_sync) = None;
                return Some(idx);
            }
            std::thread::park();
        }
    }

    /// Submit a pooled job to the executor on a claimed free slot. The slot
    /// owns the `CompressWorkspace`/output buffer: the job writes directly
    /// into them (cleared before dispatch). The job closure must be `'static`
    /// because custom executors may run it later on spawned threads; pass
    /// owned data (or `Arc` clones) into the closure.
    pub(crate) fn dispatch_pooled(
        &self,
        idx: usize,
        job: impl FnOnce(&mut CompressWorkspace, &mut Vec<u8>, &mut Vec<u8>) -> Result<(), Error>
        + Send
        + Sync
        + 'static,
    ) {
        let slot = Arc::clone(&self.slots[idx]);
        let cancel = Arc::clone(&self.cancel_flag);
        let executor = Arc::clone(&self.executor);
        executor.execute(Box::new(move || {
            let result = if cancel.is_cancelled() {
                Err(Error::Cancelled)
            } else {
                let mut guard = lock(&slot.buffers);
                clear_and_run(&mut guard, job)
            };
            finalize_slot(&slot, result);
        }));
    }

    /// Submit a scoped pooled job directly to slot `idx`, running it inline
    /// on the calling thread (no executor boxing). The job may capture stack
    /// borrows (`'a`) — sound because the job completes before this returns.
    /// No `Send`/`Sync` bound: the closure is never sent to another thread.
    /// Only for synchronous dispatch paths (MT default executor, where
    /// jobs run sequentially inside a blocking scope); do NOT use with custom
    /// executors.
    pub(crate) fn dispatch_pooled_scoped<'a>(
        &self,
        idx: usize,
        job: impl FnOnce(&mut CompressWorkspace, &mut Vec<u8>, &mut Vec<u8>) -> Result<(), Error> + 'a,
    ) {
        let slot = &self.slots[idx];
        let inner_result = if self.cancel_flag.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            let mut guard = lock(&slot.buffers);
            clear_and_run(&mut guard, job)
        };
        finalize_slot(slot, inner_result);
    }

    /// Wait (synchronously) for slot `idx` to become READY and return its
    /// output as a guard. The guard borrows the slot's buffers; read the bytes
    /// directly and release with [`RingBuffer::release_slot`].
    ///
    /// On a job error the slot is left READY with the error reported; call
    /// [`RingBuffer::release_slot`] afterwards.
    pub(crate) fn wait_ready_sync(&self, idx: usize) -> Result<SlotOutput<'_>, Error> {
        let cancel = Arc::clone(&self.cancel_flag);
        let slot = &self.slots[idx];
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(r) = ready_output(slot) {
                return r;
            }
            *lock(&slot.sync_waiter) = Some(std::thread::current());
            if let Some(r) = ready_output(slot) {
                return r;
            }
            std::thread::park();
        }
    }

    /// Wait (synchronously) for slot `idx` to become READY, ignoring the
    /// ring's cancellation flag. Used by MT abandon (`abandon_dispatched`):
    /// already-dispatched jobs must be joined to `Ready` before their slots
    /// are released, even when the caller cancelled the frame.
    pub(crate) fn wait_ready_join(&self, idx: usize) -> Result<SlotOutput<'_>, Error> {
        let slot = &self.slots[idx];
        loop {
            if let Some(r) = ready_output(slot) {
                return r;
            }
            *lock(&slot.sync_waiter) = Some(std::thread::current());
            if let Some(r) = ready_output(slot) {
                return r;
            }
            std::thread::park();
        }
    }

    /// Free slot `idx` (after the result was consumed), clearing the pooled
    /// buffers (capacity retained) and waking a parked producer.
    pub(crate) fn release_slot(&self, idx: usize) {
        let slot = &self.slots[idx];
        {
            let mut guard = lock(&slot.buffers);
            clear_slot_buffers(&mut guard);
        }
        *lock(&slot.data) = None;
        slot.state.store(SlotState::Free.into(), Ordering::Release);
        self.free_slot_waker.wake();
        let waiter = lock(&self.free_slot_sync).take();
        if let Some(t) = waiter {
            t.unpark();
        }
    }

    // ---- test-only legacy API (owned-payload path) ----

    #[cfg(test)]
    pub(crate) fn submit(
        &self,
        job: impl FnOnce() -> Result<Vec<u8>, Error> + Send + Sync + 'static,
    ) -> Result<usize, Error> {
        let Some(idx) = self.wait_free_slot_sync() else {
            return Err(Error::Cancelled);
        };
        self.dispatch_pooled(idx, move |_, _, out| {
            let bytes = job()?;
            out.extend_from_slice(&bytes);
            Ok(())
        });
        Ok(idx)
    }

    #[cfg(test)]
    pub(crate) fn submit_and_wait(
        &self,
        job: impl FnOnce() -> Result<Vec<u8>, Error> + Send + Sync + 'static,
    ) -> Result<Vec<u8>, Error> {
        let Some(idx) = self.wait_free_slot_sync() else {
            return Err(Error::Cancelled);
        };
        self.dispatch_pooled(idx, move |_, _, out| {
            let bytes = job()?;
            out.extend_from_slice(&bytes);
            Ok(())
        });
        let result = self.wait_ready_sync(idx).map(|guard| guard.to_vec());
        self.release_slot(idx);
        result
    }

    #[cfg(feature = "async")]
    pub(crate) fn poll_free_slot(
        &self,
        cx: &std::task::Context<'_>,
    ) -> std::task::Poll<Result<usize, Error>> {
        if self.cancel_flag.is_cancelled() {
            return std::task::Poll::Ready(Err(Error::Cancelled));
        }
        if let Some(idx) = self.claim_free_slot() {
            return std::task::Poll::Ready(Ok(idx));
        }
        self.free_slot_waker.register(cx.waker());
        if let Some(idx) = self.claim_free_slot() {
            return std::task::Poll::Ready(Ok(idx));
        }
        std::task::Poll::Pending
    }

    #[cfg(feature = "async")]
    pub(crate) fn poll_ready(
        &self,
        idx: usize,
        cx: &std::task::Context<'_>,
    ) -> std::task::Poll<Result<SlotOutput<'_>, Error>> {
        if self.cancel_flag.is_cancelled() {
            return std::task::Poll::Ready(Err(Error::Cancelled));
        }
        let slot = &self.slots[idx];
        if let Some(r) = ready_output(slot) {
            return std::task::Poll::Ready(r);
        }
        slot.ready_waker.register(cx.waker());
        if let Some(r) = ready_output(slot) {
            return std::task::Poll::Ready(r);
        }
        std::task::Poll::Pending
    }
}

impl Drop for RingBuffer {
    fn drop(&mut self) {
        self.cancel_flag.cancel();
        self.free_slot_waker.wake();
        let waiter = lock(&self.free_slot_sync).take();
        if let Some(t) = waiter {
            t.unpark();
        }
        for slot in &self.slots {
            slot.ready_waker.wake();
            let waiter = lock(&slot.sync_waiter).take();
            if let Some(t) = waiter {
                t.unpark();
            }
        }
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
        let idx = ring.wait_free_slot_sync().expect("free slot");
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
            claimed.push(ring.wait_free_slot_sync().expect("free slot"));
        }
        let ring2 = RingBuffer::new(Arc::new(SequentialExecutor));
        let ring2_cap = ring2.capacity();
        let _ = ring2_cap;
        let arrived_clone = Arc::clone(&arrived);
        // Simulate producer waiting on `ring` (shared? no — ring is not Send 'static; use scoped thread)
        std::thread::scope(|s| {
            s.spawn(|| {
                // This blocks until we release a slot from the main thread.
                let idx = ring.wait_free_slot_sync().expect("free slot");
                arrived_clone.lock().expect("lock").push(idx);
            });
            // Release one slot after a short delay.
            std::thread::sleep(std::time::Duration::from_millis(50));
            ring.release_slot(claimed[0]);
        });
        assert_eq!(arrived.lock().expect("lock").len(), 1);
    }

    #[test]
    fn wait_free_slot_sync_returns_none_when_cancelled() {
        let flag = Arc::new(CancelFlag::default());
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&flag));
        flag.cancel();
        assert_eq!(ring.wait_free_slot_sync(), None);
    }

    #[test]
    fn try_claim_free_slot_returns_none_when_full_but_not_cancelled() {
        let ring = seq_ring();
        let cap = ring.capacity();
        let claimed: Vec<usize> = (0..cap)
            .map(|_| ring.wait_free_slot_sync().expect("free slot"))
            .collect();
        assert_eq!(ring.try_claim_free_slot(), None);
        assert!(!ring.cancel_flag().is_cancelled());
        ring.release_slot(claimed[0]);
        assert!(ring.try_claim_free_slot().is_some());
    }

    #[test]
    fn wait_ready_sync_returns_error_when_cancelled() {
        let flag = Arc::new(CancelFlag::default());
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&flag));
        flag.cancel();
        let r = ring.wait_ready_sync(0);
        assert!(matches!(r, Err(Error::Cancelled)));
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
        let flag = Arc::new(CancelFlag::default());
        let ring = RingBuffer::with_cancel_flag(Arc::new(SequentialExecutor), Arc::clone(&flag));
        flag.cancel();
        let result = ring.submit_and_wait(|| Ok(vec![0u8]));
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[test]
    fn pooled_job_output_readable_via_guard_without_copy() {
        let ring = seq_ring();
        let idx = ring.wait_free_slot_sync().expect("free slot");
        ring.dispatch_pooled(idx, |_, _, out| {
            out.extend_from_slice(&[1u8, 2, 3]);
            Ok(())
        });
        let bytes = ring.wait_ready_sync(idx).expect("ready");
        assert_eq!(&*bytes, &[1u8, 2, 3]);
        drop(bytes);
        ring.release_slot(idx);
    }

    #[test]
    fn pooled_job_error_reported_and_released() {
        let ring = seq_ring();
        let idx = ring.wait_free_slot_sync().expect("free slot");
        ring.dispatch_pooled(idx, |_, _, _| Err(Error::InvalidState));
        let r = ring.wait_ready_sync(idx);
        assert!(matches!(r, Err(Error::InvalidState)));
        ring.release_slot(idx);
    }
}
