//! Bulk compressor.

use std::io;
use std::marker::PhantomData;

use crate::dict::EncoderDictionary;
use crate::error::Error;
use crate::io_map::map_error_code;

/// A bulk compressor. Scaffold — not implemented yet.
#[derive(Default)]
#[expect(
    dead_code,
    reason = "scaffold fields are set but not read until Phase 2/3"
)]
pub struct Compressor<'a> {
    level: i32,
    dictionary: Vec<u8>,
    _marker: PhantomData<&'a [u8]>,
}

impl Compressor<'static> {
    /// Creates a new zstd compressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(level: i32) -> io::Result<Self> {
        let _ = level;
        Err(map_error_code(Error::Unsupported))
    }

    /// Creates a new zstd compressor, using the given dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(level: i32, dictionary: &[u8]) -> io::Result<Self> {
        let _ = (level, dictionary);
        Err(map_error_code(Error::Unsupported))
    }
}

impl<'a> Compressor<'a> {
    /// Creates a new compressor using an existing `EncoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(dictionary: &EncoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the compression level used by this compressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_compression_level(&mut self, level: i32) -> io::Result<()> {
        let _ = level;
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary and compression level used by this compressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_dictionary(&mut self, level: i32, dictionary: &[u8]) -> io::Result<()> {
        let _ = (level, dictionary);
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary used by this compressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        dictionary: &EncoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }

    /// Compresses a block of data and returns the compressed result.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn compress(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        let _ = data;
        Err(map_error_code(Error::Unsupported))
    }

    /// Compresses a single block of data to the given destination buffer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn compress_to_buffer(
        &mut self,
        source: &[u8],
        destination: &mut [u8],
    ) -> io::Result<usize> {
        let _ = (source, destination);
        Err(map_error_code(Error::Unsupported))
    }
}
