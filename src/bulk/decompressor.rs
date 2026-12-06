//! Bulk decompressor.

use std::io;
use std::marker::PhantomData;

use crate::dict::DecoderDictionary;
use crate::error::Error;
use crate::io_map::{map_error_code, vec_with_capacity};

/// A bulk decompressor. Scaffold — not implemented yet.
#[derive(Default)]
#[expect(
    dead_code,
    reason = "scaffold fields are set but not read until Phase 2/3"
)]
pub struct Decompressor<'a> {
    dictionary: Vec<u8>,
    _marker: PhantomData<&'a [u8]>,
}

impl Decompressor<'static> {
    /// Creates a new zstd decompressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new() -> io::Result<Self> {
        Err(map_error_code(Error::Unsupported))
    }

    /// Creates a new zstd decompressor, using the given dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(dictionary: &[u8]) -> io::Result<Self> {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }
}

impl<'a> Decompressor<'a> {
    /// Creates a new decompressor using an existing `DecoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(dictionary: &DecoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_dictionary(&mut self, dictionary: &[u8]) -> io::Result<()> {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        dictionary: &DecoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        let _ = dictionary;
        Err(map_error_code(Error::Unsupported))
    }

    /// Decompresses a single block of data to the given destination buffer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn decompress_to_buffer(
        &mut self,
        source: &[u8],
        destination: &mut [u8],
    ) -> io::Result<usize> {
        let _ = (source, destination);
        Err(map_error_code(Error::Unsupported))
    }

    /// Decompresses a block of data and returns the decompressed result.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn decompress(&mut self, data: &[u8], capacity: usize) -> io::Result<Vec<u8>> {
        let _ = data;
        let _ = vec_with_capacity(capacity)?;
        Err(map_error_code(Error::Unsupported))
    }
}
