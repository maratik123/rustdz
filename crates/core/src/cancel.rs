//! Cancellation token for long-running compression/decompression operations.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Interface for cancellation checks, threaded through the internal core paths.
///
/// Single-threaded calls use the ZST [`NeverCancelled`] marker: the compiler
/// folds away every `is_cancelled()` check in the hot loop. Multi-threaded or
/// caller-requested paths use [`CancelFlag`].
pub trait CancelCheck {
    /// Returns true when cancellation has been signalled.
    fn is_cancelled(&self) -> bool;
}

/// ZST marker for the single-threaded mode or for calls without cancellation support.
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverCancelled;

impl CancelCheck for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Atomic flag shared across threads for cancellation.
#[derive(Debug, Default)]
pub struct CancelFlag(AtomicBool);

impl CancelFlag {
    /// Returns true if the operation has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Signals cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Clears a previous cancellation so the flag can be reused for a new
    /// operation. The caller is responsible for calling this: the next
    /// operation does NOT auto-reset the flag, so a cancelled flag stays
    /// cancelled until `reset()` is called.
    pub fn reset(&self) {
        self.0.store(false, Ordering::Release);
    }
}

impl CancelCheck for CancelFlag {
    fn is_cancelled(&self) -> bool {
        self.is_cancelled()
    }
}

/// Pass `&CancelFlag` (or `&impl CancelCheck`) without extra wrappers.
impl<T: CancelCheck + ?Sized> CancelCheck for &T {
    fn is_cancelled(&self) -> bool {
        (**self).is_cancelled()
    }
}

/// Pass `Arc<CancelFlag>` without extra wrappers.
impl<T: CancelCheck + ?Sized> CancelCheck for Arc<T> {
    fn is_cancelled(&self) -> bool {
        (**self).is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_is_not_cancelled() {
        assert!(!CancelFlag::default().is_cancelled());
    }

    #[test]
    fn cancel_marks_flag() {
        let flag = CancelFlag::default();
        flag.cancel();
        assert!(flag.is_cancelled());
    }

    #[test]
    fn never_is_always_not_cancelled() {
        assert!(!NeverCancelled.is_cancelled());
    }

    #[test]
    fn reset_clears_cancellation_and_flag_is_reusable() {
        let flag = CancelFlag::default();
        flag.cancel();
        assert!(flag.is_cancelled());
        flag.reset();
        assert!(!flag.is_cancelled());
        flag.cancel();
        assert!(flag.is_cancelled());
    }
}
