//! Public error type.

/// Errors returned by rustdz.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Magic bytes are invalid.
    #[error("invalid magic bytes")]
    InvalidMagic,
    /// Frame header is invalid.
    #[error("invalid frame header")]
    InvalidHeader,
    /// Frame header value cannot be represented.
    #[error("invalid frame header: {0}")]
    InvalidHeaderConversion(#[source] std::num::TryFromIntError),
    /// Content size is invalid.
    #[error("invalid content size")]
    InvalidContentSize,
    /// Content size is out of range.
    #[error("content size out of range: {0}")]
    ContentSizeOutOfRange(#[source] std::num::TryFromIntError),
    /// Checksum is invalid.
    #[error("invalid checksum")]
    InvalidChecksum,
    /// Checksum does not match.
    #[error("checksum mismatch")]
    ChecksumMismatch,
    /// Block header is invalid.
    #[error("invalid block")]
    InvalidBlock,
    /// Huffman table is invalid.
    #[error("invalid huffman table")]
    InvalidHuffmanTable,
    /// Huffman code is invalid.
    #[error("invalid huffman code")]
    InvalidHuffmanCode,
    /// Bit stream ended unexpectedly.
    #[error("unexpected end of bit stream")]
    UnexpectedEof,
    /// Out of memory.
    #[error("out of memory: {0}")]
    OutOfMemory(#[source] std::collections::TryReserveError),
    /// Compression level is outside the accepted range.
    #[error("invalid compression level: {0}")]
    InvalidLevel(i32),
    /// Destination buffer is too small.
    #[error("destination buffer is too small")]
    DestinationTooSmall,
    /// Operation is not supported.
    #[error("not implemented")]
    Unsupported,
}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        let kind = match e {
            Error::OutOfMemory(_) => std::io::ErrorKind::OutOfMemory,
            Error::Unsupported => std::io::ErrorKind::Unsupported,
            _ => std::io::ErrorKind::InvalidData,
        };
        Self::new(kind, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::error::Error as _;

    fn try_from_err() -> std::num::TryFromIntError {
        u8::try_from(256u16).unwrap_err()
    }

    #[test]
    fn maps_parse_variants_to_invalid_data() {
        let cases = [
            (Error::InvalidMagic, "invalid magic bytes"),
            (Error::InvalidHeader, "invalid frame header"),
            (Error::InvalidContentSize, "invalid content size"),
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
    fn conversion_variants_keep_source() {
        let io = std::io::Error::from(Error::InvalidHeaderConversion(try_from_err()));
        assert_eq!(io.kind(), std::io::ErrorKind::InvalidData);
        assert!(io.to_string().contains("invalid frame header"));
        assert!(io.source().is_some());

        let io = std::io::Error::from(Error::ContentSizeOutOfRange(try_from_err()));
        assert_eq!(io.kind(), std::io::ErrorKind::InvalidData);
        assert!(io.to_string().contains("content size out of range"));
        assert!(io.source().is_some());
    }

    #[test]
    fn maps_out_of_memory() {
        let io = std::io::Error::from(Error::OutOfMemory(
            Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err(),
        ));
        assert_eq!(io.kind(), std::io::ErrorKind::OutOfMemory);
        assert!(io.to_string().contains("out of memory"));
        assert!(io.source().is_some());
    }

    #[test]
    fn matches_conversion_variants() {
        let e = Error::InvalidHeaderConversion(try_from_err());
        assert_matches!(e, Error::InvalidHeaderConversion(_));
        let e = Error::ContentSizeOutOfRange(try_from_err());
        assert_matches!(e, Error::ContentSizeOutOfRange(_));
    }
}

#[cfg(test)]
mod unsupported_tests {
    use super::*;

    #[test]
    fn unsupported_maps_to_unsupported() {
        let io = std::io::Error::from(Error::Unsupported);
        assert_eq!(io.kind(), std::io::ErrorKind::Unsupported);
    }
}
