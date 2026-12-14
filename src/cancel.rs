//! Cancellation token for long-running compression/decompression operations.

use core::sync::atomic::{AtomicBool, Ordering};

/// A cancellation token threaded through the Sans-I/O core paths.
///
/// Zero-cost newtype over [`AtomicBool`]. `NEVER` is the static instance used
/// by the single-threaded API: it is never cancelled, so the compiler folds
/// the checks away.
#[repr(transparent)]
pub struct CancelFlag(AtomicBool);

static NEVER: CancelFlag = CancelFlag(AtomicBool::new(false));

impl CancelFlag {
    /// The never-cancelled flag, used by the single-threaded API.
    pub const NEVER: &'static Self = &NEVER;

    /// Creates a fresh, non-cancelled flag.
    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Returns true if the operation has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Signals cancellation.
    pub fn store_cancelled(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_and_never_are_not_cancelled() {
        assert!(!CancelFlag::new().is_cancelled());
        assert!(!CancelFlag::NEVER.is_cancelled());
    }

    #[test]
    fn store_cancelled_marks_flag() {
        let flag = CancelFlag::new();
        flag.store_cancelled();
        assert!(flag.is_cancelled());
    }

    #[test]
    fn never_is_always_not_cancelled() {
        assert!(!CancelFlag::NEVER.is_cancelled());
    }
}
