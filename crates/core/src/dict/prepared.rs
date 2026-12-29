//! Prepared dictionaries: `DictBytes`/`DictInner`/`CDict`/`DDict` and the
//! `EncoderDictionary`/`DecoderDictionary` wrappers over them.

use super::state::validate;
use crate::error::Error;

/// Internal dictionary bytes: either a copy or a borrow.
#[derive(Debug, Clone)]
pub(crate) enum DictBytes<'a> {
    Owned(Vec<u8>),
    Borrowed(&'a [u8]),
}

impl DictBytes<'_> {
    const fn bytes(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            Self::Borrowed(b) => b,
        }
    }
}

/// Internal repr of a prepared dictionary. Not public.
#[derive(Debug, Clone)]
pub(crate) struct DictInner<'a> {
    pub(crate) bytes: DictBytes<'a>,
    pub(crate) full_magic: bool,
    pub(crate) dict_id: u32,
    pub(crate) content_offset: usize,
}

impl DictInner<'_> {
    pub(crate) const fn bytes(&self) -> &[u8] {
        self.bytes.bytes()
    }
    pub(crate) const fn dict_id(&self) -> u32 {
        self.dict_id
    }
    pub(crate) const fn full_magic(&self) -> bool {
        self.full_magic
    }
    pub(crate) const fn content_offset(&self) -> usize {
        self.content_offset
    }
}

/// Public mirror of zstd-rs `CDict<'a>`: a digested compression dictionary.
///
/// A handle to a validated dictionary. Cloning shares the same bytes and
/// tables (cheap); the bytes are owned (`'static`) or borrowed for `'a`.
/// Field layout is intentionally opaque — accessors are `as_cdict`/`bytes()`.
#[derive(Debug, Clone)]
pub struct CDict<'a> {
    pub(crate) inner: DictInner<'a>,
    pub(crate) level: i32,
}

impl CDict<'_> {
    pub(crate) const fn level(&self) -> i32 {
        self.level
    }
    pub(crate) const fn bytes(&self) -> &[u8] {
        self.inner.bytes()
    }
    pub(crate) const fn dict_id(&self) -> u32 {
        self.inner.dict_id()
    }
    pub(crate) const fn full_magic(&self) -> bool {
        self.inner.full_magic()
    }
    pub(crate) const fn content_offset(&self) -> usize {
        self.inner.content_offset()
    }
}

/// Public mirror of zstd-rs `DDict<'a>`: a digested decompression dictionary.
#[derive(Debug, Clone)]
pub struct DDict<'a> {
    pub(crate) inner: DictInner<'a>,
}

impl DDict<'_> {
    pub(crate) const fn bytes(&self) -> &[u8] {
        self.inner.bytes()
    }
    pub(crate) const fn dict_id(&self) -> u32 {
        self.inner.dict_id()
    }
    pub(crate) const fn full_magic(&self) -> bool {
        self.inner.full_magic()
    }
    pub(crate) const fn content_offset(&self) -> usize {
        self.inner.content_offset()
    }
}

fn make_dict_inner(bytes: DictBytes<'_>) -> Result<DictInner<'_>, Error> {
    let info = validate(bytes.bytes())?;
    Ok(DictInner {
        bytes,
        full_magic: info.full_magic,
        dict_id: info.dict_id,
        content_offset: info.content_offset,
    })
}

/// Prepared dictionary for compression.
///
/// A dictionary can include its own copy of the data (if it is `'static`), or it can merely point
/// to a separate buffer (if it has another lifetime).
#[derive(Debug, Clone)]
pub struct EncoderDictionary<'a> {
    pub(crate) cdict: CDict<'a>,
}

impl EncoderDictionary<'static> {
    /// Creates a prepared dictionary for compression, or an error if zstd
    /// cannot load it.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary.
    pub fn try_copy(dictionary: &[u8], level: i32) -> Result<Self, Error> {
        Ok(Self {
            cdict: CDict {
                inner: make_dict_inner(DictBytes::Owned(dictionary.to_vec()))?,
                level,
            },
        })
    }
}

impl<'a> EncoderDictionary<'a> {
    /// Creates a prepared dictionary for compression, referencing `dictionary`
    /// without copying it, or an error if zstd cannot load it.
    ///
    /// Experimental API (always available; zstd-rs gates behind an `experimental` feature).
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary.
    pub fn try_new(dictionary: &'a [u8], level: i32) -> Result<Self, Error> {
        Ok(Self {
            cdict: CDict {
                inner: make_dict_inner(DictBytes::Borrowed(dictionary))?,
                level,
            },
        })
    }

    /// Wraps a prepared dictionary.
    #[must_use]
    pub const fn from_cdict(cdict: CDict<'a>) -> Self {
        Self { cdict }
    }
}

impl<'a> EncoderDictionary<'a> {
    /// Returns reference to the inner `CDict`.
    #[must_use]
    pub const fn as_cdict(&self) -> &CDict<'a> {
        &self.cdict
    }

    pub(crate) const fn level(&self) -> i32 {
        self.cdict.level()
    }
    pub(crate) const fn bytes(&self) -> &[u8] {
        self.cdict.bytes()
    }
    pub(crate) const fn dict_id(&self) -> u32 {
        self.cdict.dict_id()
    }
    pub(crate) const fn full_magic(&self) -> bool {
        self.cdict.full_magic()
    }
    pub(crate) const fn content_offset(&self) -> usize {
        self.cdict.content_offset()
    }
}

/// Prepared dictionary for decompression.
#[derive(Debug, Clone)]
pub struct DecoderDictionary<'a> {
    pub(crate) ddict: DDict<'a>,
}

impl DecoderDictionary<'static> {
    /// Creates a prepared dictionary for decompression, or an error if zstd
    /// cannot load it.
    ///
    /// This will copy the dictionary internally.
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary.
    pub fn try_copy(dictionary: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            ddict: DDict {
                inner: make_dict_inner(DictBytes::Owned(dictionary.to_vec()))?,
            },
        })
    }
}

impl<'a> DecoderDictionary<'a> {
    /// Creates a prepared dictionary for decompression, referencing `dict`
    /// without copying it, or an error if zstd cannot load it.
    ///
    /// Experimental API (always available; zstd-rs gates behind an `experimental` feature).
    ///
    /// # Errors
    ///
    /// Returns an error if zstd cannot load the dictionary.
    pub fn try_new(dict: &'a [u8]) -> Result<Self, Error> {
        Ok(Self {
            ddict: DDict {
                inner: make_dict_inner(DictBytes::Borrowed(dict))?,
            },
        })
    }

    /// Returns reference to the inner `DDict`.
    #[must_use]
    pub const fn as_ddict(&self) -> &DDict<'a> {
        &self.ddict
    }

    pub(crate) const fn bytes(&self) -> &[u8] {
        self.ddict.bytes()
    }
    pub(crate) const fn dict_id(&self) -> u32 {
        self.ddict.dict_id()
    }
    pub(crate) const fn full_magic(&self) -> bool {
        self.ddict.full_magic()
    }
    pub(crate) const fn content_offset(&self) -> usize {
        self.ddict.content_offset()
    }
}
