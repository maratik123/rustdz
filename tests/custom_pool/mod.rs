//! Hand-rolled thread-pool `BlockExecutor` (simulating Web Workers).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(feature = "parallel")]
type Job = Box<dyn FnOnce() + Send + Sync + 'static>;

#[cfg(feature = "parallel")]
/// Hand-rolled thread-pool `BlockExecutor` (simulating Web Workers).
pub(crate) struct PoolExecutor {
    shutdown: Arc<AtomicBool>,
    queue: Arc<Mutex<VecDeque<Job>>>,
    condvar: Arc<Condvar>,
    idle: Arc<(Mutex<()>, Condvar)>,
    enqueued: Arc<AtomicUsize>,
    executed: Arc<AtomicUsize>,
    threads: Vec<JoinHandle<()>>,
}

#[cfg(feature = "parallel")]
impl PoolExecutor {
    pub(crate) fn new(n: usize) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Mutex::new(VecDeque::<Job>::new()));
        let condvar = Arc::new(Condvar::new());
        let idle = Arc::new((Mutex::new(()), Condvar::new()));
        let enqueued = Arc::new(AtomicUsize::new(0));
        let executed = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();

        for _ in 0..n {
            let shutdown = Arc::clone(&shutdown);
            let queue = Arc::clone(&queue);
            let condvar = Arc::clone(&condvar);
            let idle = Arc::clone(&idle);
            let executed = Arc::clone(&executed);
            threads.push(std::thread::spawn(move || {
                loop {
                    let job = {
                        let mut guard = queue.lock().expect("queue lock");
                        loop {
                            if let Some(job) = guard.pop_front() {
                                break Some(job);
                            }
                            if shutdown.load(Ordering::Relaxed) {
                                return;
                            }
                            guard = condvar.wait(guard).expect("condvar wait");
                        }
                    };
                    if let Some(job) = job {
                        job();
                        executed.fetch_add(1, Ordering::Relaxed);
                        let (mutex, condvar) = &*idle;
                        let _guard = mutex.lock().expect("idle lock");
                        condvar.notify_all();
                    }
                }
            }));
        }

        Self {
            shutdown,
            queue,
            condvar,
            idle,
            enqueued,
            executed,
            threads,
        }
    }

    pub(crate) fn submitted(&self) -> usize {
        self.executed.load(Ordering::Relaxed)
    }

    /// Waits (condvar, no busy-poll, no sleep) until every submitted job has
    /// finished or `timeout` elapses. Returns true when the pool is idle.
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (mutex, condvar) = &*self.idle;
        let mut guard = mutex.lock().expect("idle lock");
        loop {
            if self.enqueued.load(Ordering::Relaxed) == self.executed.load(Ordering::Relaxed) {
                return true;
            }
            let remaining = deadline.checked_duration_since(Instant::now());
            let Some(remaining) = remaining else {
                return false;
            };
            let (g, _timeout) = condvar
                .wait_timeout(guard, remaining)
                .expect("idle condvar");
            guard = g;
        }
    }
}

#[cfg(feature = "parallel")]
impl rustdz::parallel::BlockExecutor for PoolExecutor {
    fn execute(&self, job: Job) {
        if self.shutdown.load(Ordering::Relaxed) {
            return; // job dropped — pool is shutting down
        }
        self.enqueued.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.queue.lock().expect("queue lock");
        guard.push_back(job);
        drop(guard);
        self.condvar.notify_one();
    }
}

#[cfg(feature = "parallel")]
impl Drop for PoolExecutor {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.condvar.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
