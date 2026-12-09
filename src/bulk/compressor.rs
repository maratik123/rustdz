//! Bulk compressor.

use std::io;
use std::marker::PhantomData;

use crate::compress::encode_frame;
use crate::dict::EncoderDictionary;
use crate::io_map::{map_error_code, unsupported};

/// A bulk compressor.
#[derive(Default, Debug)]
pub struct Compressor<'a> {
    level: i32,
    _marker: PhantomData<&'a [u8]>,
}

impl Compressor<'static> {
    /// Creates a new zstd compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range
    /// ([`crate::compression_level_range()`]).
    pub fn new(level: i32) -> io::Result<Self> {
        validate_level(level)?;
        Ok(Self {
            level,
            _marker: PhantomData,
        })
    }

    /// Creates a new zstd compressor, using the given dictionary.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_level: i32, _dictionary: &[u8]) -> io::Result<Self> {
        Err(unsupported())
    }
}

impl<'a> Compressor<'a> {
    /// Creates a new compressor using an existing `EncoderDictionary`.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(_dictionary: &EncoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Changes the compression level used by this compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range
    /// ([`crate::compression_level_range()`]).
    pub fn set_compression_level(&mut self, level: i32) -> io::Result<()> {
        validate_level(level)?;
        self.level = level;
        Ok(())
    }

    /// Changes the dictionary and compression level used by this compressor.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_dictionary(&mut self, _level: i32, _dictionary: &[u8]) -> io::Result<()> {
        Err(unsupported())
    }

    /// Changes the dictionary used by this compressor.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        _dictionary: &EncoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        Err(unsupported())
    }

    /// Compresses a block of data and returns the compressed result.
    ///
    /// The level controls the core encoder's parameters (hash table bits,
    /// minimum match length); a level of `0` also uses zstd's default
    /// (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an error if the data cannot be encoded.
    pub fn compress(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        encode_frame(data, false, self.level).map_err(map_error_code)
    }

    /// Compresses a single block of data to the given destination buffer.
    ///
    /// Returns the number of bytes written, or an error if the destination
    /// is too small (or the data cannot be encoded).
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or encoding fails.
    pub fn compress_to_buffer(
        &mut self,
        source: &[u8],
        destination: &mut [u8],
    ) -> io::Result<usize> {
        let frame = encode_frame(source, false, self.level).map_err(map_error_code)?;
        if frame.len() > destination.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "destination buffer is too small: {} bytes needed, {} given",
                    frame.len(),
                    destination.len()
                ),
            ));
        }
        destination[..frame.len()].copy_from_slice(&frame);
        Ok(frame.len())
    }
}

fn validate_level(level: i32) -> io::Result<()> {
    if !crate::compression_level_range().contains(&level) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid compression level: {level}"),
        ));
    }
    Ok(())
}
