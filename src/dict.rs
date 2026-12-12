//! Train a dictionary from various sources.

use std::io;

use crate::io_map::{create_dict_context, unsupported};

const ZSTD_MAGIC_DICTIONARY: u32 = 0xEC30_A437;

/// Error mirroring zstd-rs `invalid_dictionary()`.
fn invalid_dictionary() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "zstd could not load the dictionary",
    )
}

/// Parsed result of a validated dictionary.
#[expect(dead_code, reason = "scaffold fields used once Phase 4.1.2 lands")]
struct DictInfo {
    full_magic: bool,
    dict_id: u32,
}

/// Validates dictionary bytes, mirroring C `ZSTD_DDict`/`ZSTD_CDict` load:
/// no magic -> rawContent (always accepted); magic -> fullDict (header +
/// tables). Full table parsing is deferred — only the magic + size/header is
/// checked here.
fn validate(dict: &[u8]) -> io::Result<DictInfo> {
    if dict.len() >= 4
        && u32::from_le_bytes([dict[0], dict[1], dict[2], dict[3]]) == ZSTD_MAGIC_DICTIONARY
    {
        if dict.len() < 8 {
            return Err(invalid_dictionary());
        }
        let dict_id =
            u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]);
        Ok(DictInfo {
            full_magic: true,
            dict_id,
        })
    } else {
        Ok(DictInfo {
            full_magic: false,
            dict_id: 0,
        })
    }
}

/// Internal dictionary bytes: either a copy or a borrow.
#[expect(dead_code, reason = "scaffold types used once Phase 4.1.2 lands")]
enum DictBytes<'a> {
    Owned(Vec<u8>),
    Borrowed(&'a [u8]),
}

/// Internal repr of a prepared dictionary. Not public.
#[expect(dead_code, reason = "scaffold fields used once Phase 4.1.2 lands")]
struct DictInner<'a> {
    bytes: DictBytes<'a>,
    full_magic: bool,
    dict_id: u32,
}

/// Prepared dictionary for compression. Scaffold — not implemented yet.
pub struct EncoderDictionary<'a> {
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    inner: DictInner<'a>,
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    level: i32,
}

impl EncoderDictionary<'static> {
    /// Creates a prepared dictionary for compression.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Panics
    ///
    /// Panics because the dictionary is not implemented yet.
    #[expect(
        clippy::expect_used,
        reason = "compatibility layer: panic-version of try_copy, mirrors zstd-rs"
    )]
    #[must_use]
    pub fn copy(dictionary: &[u8], level: i32) -> Self {
        Self::try_copy(dictionary, level).expect("dictionary is not implemented yet")
    }

    /// Creates a prepared dictionary for compression, or an error if zstd
    /// cannot load it.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary, or if the
    /// dictionary is not implemented yet.
    pub fn try_copy(dictionary: &[u8], level: i32) -> io::Result<Self> {
        let _ = validate(dictionary)?;
        let _ = level;
        Err(unsupported())
    }
}

impl<'a> EncoderDictionary<'a> {
    /// Creates a prepared dictionary for compression, referencing `dictionary`
    /// without copying it.
    ///
    /// # Panics
    ///
    /// Panics because the dictionary is not implemented yet.
    #[expect(
        clippy::expect_used,
        reason = "compatibility layer: panic-version of try_new, mirrors zstd-rs"
    )]
    #[must_use]
    pub fn new(dictionary: &'a [u8], level: i32) -> Self {
        Self::try_new(dictionary, level).expect("dictionary is not implemented yet")
    }

    /// Creates a prepared dictionary for compression, referencing `dictionary`
    /// without copying it, or an error if zstd cannot load it.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary, or if the
    /// dictionary is not implemented yet.
    pub fn try_new(dictionary: &'a [u8], level: i32) -> io::Result<Self> {
        let _ = validate(dictionary)?;
        let _ = level;
        Err(unsupported())
    }
}

/// Prepared dictionary for decompression. Scaffold — not implemented yet.
pub struct DecoderDictionary<'a> {
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    inner: DictInner<'a>,
}

impl DecoderDictionary<'static> {
    /// Creates a prepared dictionary for decompression.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Panics
    ///
    /// Panics because the dictionary is not implemented yet.
    #[expect(
        clippy::expect_used,
        reason = "compatibility layer: panic-version of try_copy, mirrors zstd-rs"
    )]
    #[must_use]
    pub fn copy(dictionary: &[u8]) -> Self {
        Self::try_copy(dictionary).expect("dictionary is not implemented yet")
    }

    /// Creates a prepared dictionary for decompression, or an error if zstd
    /// cannot load it.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary, or if the
    /// dictionary is not implemented yet.
    pub fn try_copy(dictionary: &[u8]) -> io::Result<Self> {
        let _ = validate(dictionary)?;
        Err(unsupported())
    }
}

impl<'a> DecoderDictionary<'a> {
    /// Creates a prepared dictionary for decompression, referencing `dict`
    /// without copying it.
    ///
    /// # Panics
    ///
    /// Panics because the dictionary is not implemented yet.
    #[expect(
        clippy::expect_used,
        reason = "compatibility layer: panic-version of try_new, mirrors zstd-rs"
    )]
    #[must_use]
    pub fn new(dict: &'a [u8]) -> Self {
        Self::try_new(dict).expect("dictionary is not implemented yet")
    }

    /// Creates a prepared dictionary for decompression, referencing `dict`
    /// without copying it, or an error if zstd cannot load it.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary, or if the
    /// dictionary is not implemented yet.
    pub fn try_new(dict: &'a [u8]) -> io::Result<Self> {
        let _ = validate(dict)?;
        Err(unsupported())
    }
}

/// Trains a dictionary from a big continuous chunk of data, with all samples
/// contiguous in memory.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn from_continuous(
    _sample_data: &[u8],
    _sample_sizes: &[usize],
    _max_size: usize,
) -> io::Result<Vec<u8>> {
    create_dict_context().map(|()| Vec::new())
}

/// Trains a dictionary from multiple samples.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn from_samples<S: AsRef<[u8]>>(_samples: &[S], _max_size: usize) -> io::Result<Vec<u8>> {
    create_dict_context().map(|()| Vec::new())
}

/// Trains a dictionary from an iterator of samples.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn from_sample_iterator<I, R>(_samples: I, _max_size: usize) -> io::Result<Vec<u8>>
where
    I: IntoIterator<Item = io::Result<R>>,
    R: io::Read,
{
    create_dict_context().map(|()| Vec::new())
}

/// Trains a dictionary from a list of files.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn from_files<I, P>(_filenames: I, _max_size: usize) -> io::Result<Vec<u8>>
where
    P: AsRef<std::path::Path>,
    I: IntoIterator<Item = P>,
{
    create_dict_context().map(|()| Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_full_dict(dict_id: u32) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
        d.extend_from_slice(&dict_id.to_le_bytes());
        d.extend_from_slice(&[0u8; 16]); // placeholder table bytes
        d
    }

    #[test]
    fn raw_content_is_valid() {
        let info = validate(&[0x01, 0x02, 0x03, 0x04]).expect("raw content should be valid");
        assert!(!info.full_magic);
        assert_eq!(info.dict_id, 0);
    }

    #[test]
    fn magic_with_too_short_header_is_rejected() {
        let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        let err = match validate(&dict) {
            Ok(_) => panic!("short header should be rejected"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(err.to_string(), "zstd could not load the dictionary");
    }

    #[test]
    fn full_dict_parses_id() {
        let dict = synthetic_full_dict(0x1234_5678);
        let info = validate(&dict).expect("valid full dict should parse");
        assert!(info.full_magic);
        assert_eq!(info.dict_id, 0x1234_5678);
    }

    #[test]
    fn magic_mismatch_is_raw_content_ok() {
        // Wrong magic where a full dict is expected falls back to rawContent,
        // mirroring C auto mode (only a present magic triggers full validation).
        let dict = vec![0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0];
        let info = validate(&dict).expect("non-magic content should parse as rawContent");
        assert!(!info.full_magic);
        assert_eq!(info.dict_id, 0);
    }

    #[test]
    fn try_copy_rejects_corrupt_header() {
        let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        let err = match DecoderDictionary::try_copy(&dict) {
            Ok(_) => panic!("corrupt header must error"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
