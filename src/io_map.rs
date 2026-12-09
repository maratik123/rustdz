//! Internal `io::Error` mapping helpers for the zstd-rs compatibility boundary.

use std::io;

use crate::error::Error;

/// Maps an internal `Error` to `std::io::Error`.
pub(crate) fn map_error_code(err: Error) -> io::Error {
    io::Error::from(err)
}

/// Builds the "not implemented" scaffold error. Canonical path for all
/// scaffold errors; it is crate-internal, not public API.
pub(crate) fn unsupported() -> io::Error {
    map_error_code(Error::Unsupported)
}

/// Allocates a `Vec<u8>` with the given capacity, returning an `OutOfMemory`
/// error instead of aborting on allocation failure.
pub(crate) fn vec_with_capacity(capacity: usize) -> io::Result<Vec<u8>> {
    let mut vec = Vec::<u8>::new();
    vec.try_reserve_exact(capacity)
        .map_err(Error::OutOfMemory)?;
    Ok(vec)
}

/// Scaffold — bulk context creation lands in Phase 2/3.
#[expect(dead_code, reason = "scaffold helper used once Phase 2/3 lands")]
pub(crate) fn create_bulk_context() -> io::Result<()> {
    Err(unsupported())
}

/// Scaffold — stream context creation lands in Phase 2/3.
#[expect(dead_code, reason = "scaffold helper used once Phase 2/3 lands")]
pub(crate) fn create_stream_context() -> io::Result<()> {
    Err(unsupported())
}

/// Scaffold — dictionary context creation lands in Phase 4.
pub(crate) fn create_dict_context() -> io::Result<()> {
    Err(unsupported())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn out_of_memory_keeps_message_and_kind() {
        let io = map_error_code(Error::OutOfMemory(
            Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err(),
        ));
        assert_eq!(io.kind(), io::ErrorKind::OutOfMemory);
        assert!(io.to_string().contains("out of memory"));
        assert!(io.source().is_some());
    }

    #[test]
    fn other_variants_use_from_error() {
        let io = map_error_code(Error::InvalidMagic);
        assert_eq!(io.kind(), io::ErrorKind::InvalidData);
        assert_eq!(io.to_string(), "invalid magic bytes");
    }

    #[test]
    fn vec_with_capacity_allocates() {
        let v = vec_with_capacity(1024).expect("allocation should succeed");
        assert_eq!(v.len(), 0);
        assert!(v.capacity() >= 1024);
    }
}
