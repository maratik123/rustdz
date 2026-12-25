//! Public error type.

use std::io;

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
    /// Invalid parameter or argument.
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
    /// A parameter or feature is not yet implemented.
    #[error("not implemented: {0}")]
    NotYetImplemented(&'static str),
    /// Operation is not allowed in the current state (e.g. write after finish).
    #[error("invalid state")]
    InvalidState,
    /// Dictionary header is invalid.
    #[error("zstd could not load the dictionary")]
    InvalidDictionary,
    /// The operation was cancelled via a [`CancelFlag`](crate::CancelFlag).
    #[error("operation cancelled")]
    Cancelled,
    /// I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Maps an internal `Error` to `std::io::Error`.
///
/// Only used at the `std::io::Read`/`std::io::Write` trait boundary; the
/// public API reports `rustdz::Error` directly.
impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        let kind = match e {
            Error::OutOfMemory(_) => io::ErrorKind::OutOfMemory,
            Error::Cancelled => io::ErrorKind::Interrupted,
            Error::Io(ref e) => e.kind(),
            Error::InvalidArgument(_)
            | Error::NotYetImplemented(_)
            | Error::InvalidState
            | Error::InvalidHeaderConversion(_)
            | Error::ContentSizeOutOfRange(_) => io::ErrorKind::InvalidInput,
            _ => io::ErrorKind::InvalidData,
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
            let io = io::Error::from(e);
            assert_eq!(io.kind(), io::ErrorKind::InvalidData);
            assert_eq!(io.to_string(), msg);
        }
    }

    #[test]
    fn conversion_variants_map_to_invalid_input() {
        let io = io::Error::from(Error::InvalidHeaderConversion(try_from_err()));
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert!(io.to_string().contains("invalid frame header"));
        assert!(io.source().is_some());

        let io = io::Error::from(Error::ContentSizeOutOfRange(try_from_err()));
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert!(io.to_string().contains("content size out of range"));
        assert!(io.source().is_some());
    }

    #[test]
    fn maps_out_of_memory() {
        let io = io::Error::from(Error::OutOfMemory(
            Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err(),
        ));
        assert_eq!(io.kind(), io::ErrorKind::OutOfMemory);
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

    #[test]
    fn invalid_argument_maps_to_invalid_input() {
        let io = io::Error::from(Error::InvalidArgument("bad parameter"));
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(io.to_string(), "invalid argument: bad parameter");
    }

    #[test]
    fn not_yet_implemented_maps_to_invalid_input() {
        let io = io::Error::from(Error::NotYetImplemented("parameter not implemented"));
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(io.to_string(), "not implemented: parameter not implemented");
    }

    #[test]
    fn invalid_state_maps_to_invalid_input() {
        let io = io::Error::from(Error::InvalidState);
        assert_eq!(io.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(io.to_string(), "invalid state");
    }

    #[test]
    fn io_variant_keeps_kind_and_source() {
        let io = io::Error::from(Error::Io(io::Error::new(io::ErrorKind::WouldBlock, "busy")));
        assert_eq!(io.kind(), io::ErrorKind::WouldBlock);
        assert!(io.source().is_some());

        let nested = Error::Io(io::Error::new(io::ErrorKind::BrokenPipe, "pipe"));
        let io = io::Error::from(nested);
        assert_eq!(io.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn io_error_converts_via_from() {
        let err = Error::from(io::Error::new(io::ErrorKind::NotFound, "missing"));
        let io = io::Error::from(err);
        assert_eq!(io.kind(), io::ErrorKind::NotFound);
    }
}
