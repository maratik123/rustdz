//! Bulk compressor.

use std::fmt;
use std::io;
use std::marker::PhantomData;

use crate::compress::DEFAULT_MAX_BLOCK_SIZE;
use crate::compress::params::{WINDOWLOG_MAX, WINDOWLOG_MIN};
use crate::compress::{FrameSettings, encode_frame_into_slice, encode_frame_with_settings};
use crate::dict::{DictState, EncoderDictionary};
use crate::io_map::map_error_code;

/// A bulk compressor.
pub struct Compressor<'a> {
    level: i32,
    window_log: Option<u32>,
    dictionary: Option<DictState<'a>>,
    _marker: PhantomData<&'a [u8]>,
}

impl fmt::Debug for Compressor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compressor")
            .field("level", &self.level)
            .field("window_log", &self.window_log)
            .field("dictionary", &self.dictionary)
            .finish_non_exhaustive()
    }
}

impl Default for Compressor<'static> {
    fn default() -> Self {
        Self {
            level: crate::DEFAULT_COMPRESSION_LEVEL,
            window_log: None,
            dictionary: None,
            _marker: PhantomData,
        }
    }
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
            window_log: None,
            dictionary: None,
            _marker: PhantomData,
        })
    }
}

impl<'a> Compressor<'a> {
    /// Creates a new zstd compressor, using the given dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// dictionary cannot be used.
    pub fn with_dictionary(level: i32, dictionary: &'a [u8]) -> io::Result<Self> {
        validate_level(level)?;
        validate_raw_dict(dictionary)?;
        Ok(Self {
            level,
            window_log: None,
            dictionary: Some(DictState::RawBorrowed(dictionary)),
            _marker: PhantomData,
        })
    }

    /// Creates a new compressor using an existing `EncoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range.
    pub fn with_prepared_dictionary<'b>(dictionary: &'a EncoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        Ok(Self {
            level: dictionary.level(),
            window_log: None,
            dictionary: Some(DictState::Prepared(dictionary)),
            _marker: PhantomData,
        })
    }

    /// Changes the compression level used by this compressor.
    ///
    /// *This will clear any dictionary previously registered.*
    ///
    /// If you want to keep the existing dictionary, you will need to pass it again to
    /// `Self::set_dictionary` instead of using this method.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range
    /// ([`crate::compression_level_range()`]).
    pub fn set_compression_level(&mut self, level: i32) -> io::Result<()> {
        validate_level(level)?;
        self.level = level;
        self.dictionary = None;
        Ok(())
    }

    /// Changes the window log used by this compressor (overrides the default).
    ///
    /// # Errors
    ///
    /// Returns an error if the window log is outside [10, 31] (`ZSTD_WINDOWLOG_MIN`/`MAX`).
    pub fn window_log(&mut self, window_log: u32) -> io::Result<()> {
        if !(WINDOWLOG_MIN..=WINDOWLOG_MAX).contains(&window_log) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid window log: {window_log}"),
            ));
        }
        self.window_log = Some(window_log);
        Ok(())
    }

    /// Changes the dictionary and compression level used by this compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the level is outside the accepted range or the
    /// dictionary cannot be used.
    pub fn set_dictionary(&mut self, level: i32, dictionary: &'a [u8]) -> io::Result<()> {
        validate_level(level)?;
        validate_raw_dict(dictionary)?;
        self.level = level;
        self.dictionary = Some(DictState::RawBorrowed(dictionary));
        Ok(())
    }

    /// Changes the dictionary used by this compressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the prepared dictionary's level is invalid.
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        dictionary: &'a EncoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        self.level = dictionary.level();
        self.dictionary = Some(DictState::Prepared(dictionary));
        Ok(())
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
        encode_frame_with_settings(
            data,
            false,
            self.level,
            self.window_log.unwrap_or(0),
            &FrameSettings {
                block_size_max: DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: true,
                content_size: Some(data.len() as u64),
                dictionary: self.dictionary.clone(),
            },
        )
        .map_err(map_error_code)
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
        encode_frame_into_slice(
            source,
            false,
            self.level,
            self.window_log.unwrap_or(0),
            &FrameSettings {
                block_size_max: DEFAULT_MAX_BLOCK_SIZE,
                magicbytes: true,
                content_size: Some(source.len() as u64),
                dictionary: self.dictionary.clone(),
            },
            destination,
        )
        .map_err(map_error_code)
    }
}

fn validate_raw_dict(dictionary: &[u8]) -> io::Result<()> {
    // Reuse the encoder-dict validation path: raw content is accepted, a
    // corrupt full-dict header is rejected.
    EncoderDictionary::try_new(dictionary, 0)?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::header::parse::parse_header;

    #[test]
    fn raw_dict_frame_has_no_dict_id() {
        let mut c = Compressor::with_dictionary(3, b"raw prefix, no magic").unwrap();
        let data = b"hello world";
        let frame = c.compress(data).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }

    #[test]
    fn prepared_dict_frame_has_dict_id() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        let data = b"hello world";
        let frame = c.compress(data).unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert_eq!(header.dict_id, Some(0x1234_5678));
    }

    #[test]
    fn with_dictionary_rejects_invalid_level_and_corrupt_header() {
        assert!(Compressor::with_dictionary(23, b"dict").is_err());
        assert!(Compressor::with_dictionary(3, &0xEC30_A437u32.to_le_bytes()).is_err());
        // magic + dictID with no entropy tables is a corrupt header
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0xEC30_A437u32.to_le_bytes());
        bytes.extend_from_slice(&0x42u32.to_le_bytes());
        assert!(Compressor::with_dictionary(3, &bytes).is_err());
    }

    #[test]
    fn window_log_validates_range() {
        let mut c = Compressor::new(3).unwrap();
        assert!(c.window_log(9).is_err());
        assert!(c.window_log(32).is_err());
        assert!(c.window_log(10).is_ok());
        assert!(c.window_log(31).is_ok());
    }

    #[test]
    fn window_log_feeds_compress() {
        let mut c = Compressor::new(3).unwrap();
        c.window_log(14).unwrap();
        let a = c.compress(&vec![0x42u8; 40_000]).unwrap();
        let mut c2 = Compressor::new(3).unwrap(); // default (no override)
        let b = c2.compress(&vec![0x42u8; 40_000]).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn set_compression_level_clears_dictionary() {
        let bytes = crate::dict::valid_full_dict(
            0x1234_5678,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut c = Compressor::with_prepared_dictionary(&dict).unwrap();
        c.set_compression_level(5).unwrap();
        let frame = c.compress(b"hello world").unwrap();
        let r = &frame[4..];
        let (header, _) = parse_header(r).unwrap();
        assert!(header.dict_id.is_none());
    }
}
