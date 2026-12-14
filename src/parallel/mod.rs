//! Block executor abstraction for parallel/async wrappers (Phase 6.3).

use std::sync::Arc;

/// Shared handle to a block executor — the type `Encoder`/`AsyncEncoder`
/// constructors take.
pub type SharedExecutor = Arc<dyn BlockExecutor>;

/// Abstraction over the job scheduler (thread pool, Web Workers, etc.).
///
/// `execute` is synchronous: it submits the job and returns only after the
/// job has completed (for `SequentialExecutor`, it runs the job inline on the
/// current thread).
pub trait BlockExecutor: Send + Sync {
    /// Run `job`. Must not block the caller beyond what the executor semantics
    /// require (`SequentialExecutor` runs it synchronously).
    fn execute<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static;
}

/// Executor that runs every job synchronously on the current thread.
/// Default executor.
#[derive(Clone, Copy, Debug, Default)]
pub struct SequentialExecutor;

impl BlockExecutor for SequentialExecutor {
    fn execute<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        job();
    }
}

/// Executor that submits jobs to the global rayon thread pool.
#[cfg(feature = "rayon")]
pub struct RayonExecutor;

#[cfg(feature = "rayon")]
impl BlockExecutor for RayonExecutor {
    fn execute<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        rayon::spawn(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn sequential_runs_job_synchronously() {
        let executor = SequentialExecutor;
        let ran = Arc::new(Mutex::new(false));
        let ran_clone = Arc::clone(&ran);
        executor.execute(move || {
            *ran_clone.lock().expect("lock") = true;
        });
        assert!(*ran.lock().expect("lock"));
    }

    #[test]
    fn sequential_runs_in_calling_thread() {
        let executor = SequentialExecutor;
        let main = std::thread::current().id();
        let seen = Arc::new(Mutex::new(None::<std::thread::ThreadId>));
        let seen_clone = Arc::clone(&seen);
        executor.execute(move || {
            *seen_clone.lock().expect("lock") = Some(std::thread::current().id());
        });
        assert_eq!(*seen.lock().expect("lock"), Some(main));
    }

    #[cfg(feature = "rayon")]
    #[test]
    fn rayon_executor_runs_job() {
        let executor = RayonExecutor;
        let (tx, rx) = std::sync::mpsc::channel();
        executor.execute(move || {
            tx.send(()).expect("send");
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("rayon job must run");
    }
}
