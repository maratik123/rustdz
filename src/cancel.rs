//! Cancellation token for long-running compression/decompression operations.

use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Interface for cancellation checks, threaded through the internal core paths.
///
/// Single-threaded calls use the ZST [`NeverCancelled`] marker: the compiler
/// folds away every `is_cancelled()` check in the hot loop. Multi-threaded or
/// caller-requested paths use [`CancelFlag`].
pub(crate) trait CancelCheck {
    fn is_cancelled(&self) -> bool;
}

/// ZST marker for the single-threaded mode or for calls without cancellation support.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NeverCancelled;

impl CancelCheck for NeverCancelled {
    #[inline]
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
}

impl CancelCheck for CancelFlag {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.is_cancelled()
    }
}

/// Pass `&CancelFlag` (or `&impl CancelCheck`) without extra wrappers.
impl<T: CancelCheck + ?Sized> CancelCheck for &T {
    #[inline]
    fn is_cancelled(&self) -> bool {
        (**self).is_cancelled()
    }
}

/// Pass `Arc<CancelFlag>` without extra wrappers.
impl<T: CancelCheck + ?Sized> CancelCheck for Arc<T> {
    #[inline]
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
}
