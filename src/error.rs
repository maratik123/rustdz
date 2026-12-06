//! Public error type.

/// Errors returned by rustdz.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Magic bytes are invalid.
    #[error("invalid magic bytes")]
    InvalidMagic,
    /// Frame header is invalid.
    #[error("invalid frame header")]
    InvalidHeader,
    /// Content size is invalid.
    #[error("invalid content size")]
    InvalidContentSize,
    /// Content size is out of range.
    #[error("content size out of range")]
    ContentSizeOutOfRange,
    /// Checksum is invalid.
    #[error("invalid checksum")]
    InvalidChecksum,
    /// Checksum does not match.
    #[error("checksum mismatch")]
    ChecksumMismatch,
}
