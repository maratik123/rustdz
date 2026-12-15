//! Hand-rolled thread-pool `BlockExecutor` (simulating Web Workers).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

#[cfg(feature = "parallel")]
type Job = Box<dyn FnOnce() + Send + Sync + 'static>;

#[cfg(feature = "parallel")]
/// Hand-rolled thread-pool `BlockExecutor` (simulating Web Workers).
pub(crate) struct PoolExecutor {
    shutdown: Arc<AtomicBool>,
    queue: Arc<Mutex<VecDeque<Job>>>,
    condvar: Arc<Condvar>,
    executed: Arc<AtomicUsize>,
    threads: Vec<JoinHandle<()>>,
}

#[cfg(feature = "parallel")]
impl PoolExecutor {
    pub(crate) fn new(n: usize) -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Mutex::new(VecDeque::<Job>::new()));
        let condvar = Arc::new(Condvar::new());
        let executed = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();

        for _ in 0..n {
            let shutdown = Arc::clone(&shutdown);
            let queue = Arc::clone(&queue);
            let condvar = Arc::clone(&condvar);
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
                    }
                }
            }));
        }

        Self {
            shutdown,
            queue,
            condvar,
            executed,
            threads,
        }
    }

    pub(crate) fn submitted(&self) -> usize {
        self.executed.load(Ordering::Relaxed)
    }
}

#[cfg(feature = "parallel")]
impl rustdz::parallel::BlockExecutor for PoolExecutor {
    fn execute(&self, job: Job) {
        if self.shutdown.load(Ordering::Relaxed) {
            return; // job dropped — pool is shutting down
        }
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
