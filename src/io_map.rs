//! Internal `io::Error` mapping helpers for the zstd-rs compatibility boundary.

use std::io;

use crate::Error;

/// Maps an internal `Error` to `std::io::Error`.
///
/// `OutOfMemory` is returned unwrapped (kind = `OutOfMemory`), matching zstd-rs.
pub(crate) fn map_error_code(err: Error) -> io::Error {
    match err {
        Error::OutOfMemory => io::Error::from(io::ErrorKind::OutOfMemory),
        _ => io::Error::from(err),
    }
}

/// Allocates a `Vec<u8>` with the given capacity, returning an `OutOfMemory`
/// error instead of aborting on allocation failure.
pub(crate) fn vec_with_capacity(capacity: usize) -> io::Result<Vec<u8>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(capacity)
        .map_err(|_| map_error_code(Error::OutOfMemory))?;
    Ok(vec)
}

/// Scaffold — bulk context creation lands in Phase 2/3.
#[expect(dead_code, reason = "scaffold helper used once Phase 2/3 lands")]
pub(crate) fn create_bulk_context() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Scaffold — stream context creation lands in Phase 2/3.
#[expect(dead_code, reason = "scaffold helper used once Phase 2/3 lands")]
pub(crate) fn create_stream_context() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Scaffold — dictionary context creation lands in Phase 4.
pub(crate) fn create_dict_context() -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_memory_is_not_wrapped() {
        let io = map_error_code(Error::OutOfMemory);
        assert_eq!(io.kind(), io::ErrorKind::OutOfMemory);
        assert_eq!(io.to_string(), "out of memory");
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
