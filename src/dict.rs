//! Train a dictionary from various sources.

use std::io;

use crate::io_map::create_dict_context;

/// Prepared dictionary for compression. Scaffold — not implemented yet.
pub struct EncoderDictionary<'a> {
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    dictionary: Vec<u8>,
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    level: i32,
    _marker: std::marker::PhantomData<&'a [u8]>,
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
    /// Always returns an error (not implemented).
    pub fn try_copy(dictionary: &[u8], level: i32) -> io::Result<Self> {
        let _ = (dictionary, level);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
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
    /// Always returns an error (not implemented).
    pub fn try_new(dictionary: &'a [u8], level: i32) -> io::Result<Self> {
        let _ = (dictionary, level);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

/// Prepared dictionary for decompression. Scaffold — not implemented yet.
pub struct DecoderDictionary<'a> {
    #[expect(dead_code, reason = "scaffold fields used once Phase 4 lands")]
    dictionary: Vec<u8>,
    _marker: std::marker::PhantomData<&'a [u8]>,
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
    /// Always returns an error (not implemented).
    pub fn try_copy(dictionary: &[u8]) -> io::Result<Self> {
        let _ = dictionary;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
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
    /// Always returns an error (not implemented).
    pub fn try_new(dict: &'a [u8]) -> io::Result<Self> {
        let _ = dict;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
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
