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
    /// Out of memory.
    #[error("out of memory")]
    OutOfMemory,
    /// Operation is not supported.
    #[error("not implemented")]
    Unsupported,
}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        let kind = match e {
            Error::OutOfMemory => std::io::ErrorKind::OutOfMemory,
            Error::Unsupported => std::io::ErrorKind::Unsupported,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_parse_variants_to_invalid_data() {
        let cases = [
            (Error::InvalidMagic, "invalid magic bytes"),
            (Error::InvalidHeader, "invalid frame header"),
            (Error::InvalidContentSize, "invalid content size"),
            (Error::ContentSizeOutOfRange, "content size out of range"),
            (Error::InvalidChecksum, "invalid checksum"),
            (Error::ChecksumMismatch, "checksum mismatch"),
        ];
        for (e, msg) in cases {
            let io = std::io::Error::from(e);
            assert_eq!(io.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(io.to_string(), msg);
        }
    }

    #[test]
    fn maps_out_of_memory() {
        let io = std::io::Error::from(Error::OutOfMemory);
        assert_eq!(io.kind(), std::io::ErrorKind::OutOfMemory);
        assert_eq!(io.to_string(), "out of memory");
    }
}
