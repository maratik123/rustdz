//! Train a dictionary from various sources.

use std::io;

/// Prepared dictionary for compression. Scaffold — not implemented yet.
pub struct EncoderDictionary<'a> {
    _marker: std::marker::PhantomData<&'a [u8]>,
}

/// Prepared dictionary for decompression. Scaffold — not implemented yet.
pub struct DecoderDictionary<'a> {
    _marker: std::marker::PhantomData<&'a [u8]>,
}

/// Trains a dictionary from a continuous buffer and sample sizes.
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
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}

/// Trains a dictionary from multiple samples.
///
/// Scaffold — not implemented yet.
///
/// # Errors
///
/// Always returns an error (not implemented).
pub fn from_samples<S: AsRef<[u8]>>(_samples: &[S], _max_size: usize) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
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
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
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
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "not implemented",
    ))
}
