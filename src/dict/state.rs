//! Dictionary state and validation: `DictState`, the `dict_prefix`
//! reference-window prefix, and the `validate` / `validate_full_header`
//! header checks shared by prepared-dictionary construction and training.

use std::borrow::Cow;

use super::{DecoderDictionary, EncoderDictionary};
use crate::error::Error;

pub(crate) const ZSTD_MAGIC_DICTIONARY: u32 = 0xEC30_A437;

/// Error mirroring zstd-rs `invalid_dictionary()`.
pub(crate) const fn invalid_dictionary() -> Error {
    Error::InvalidDictionary
}

/// Parsed result of a validated dictionary.
pub(crate) struct DictInfo {
    pub(crate) full_magic: bool,
    pub(crate) dict_id: u32,
    /// Offset of the dictionary content within the dict bytes (after the
    /// entropy header); `0` for raw-content dictionaries.
    pub(crate) content_offset: usize,
}

/// Validates dictionary bytes, mirroring C `ZSTD_DDict`/`ZSTD_CDict` load:
/// no magic -> rawContent (always accepted); magic -> fullDict (validated by
/// parsing the header: Huffman literals table, three FSE `NCount` headers
/// (offcode / matchLength / litLength) and the 12-byte repStartValue).
pub(crate) fn validate(dict: &[u8]) -> Result<DictInfo, Error> {
    let Some((head, rest)) = dict.split_first_chunk::<8>() else {
        // A magic prefix without the 8-byte header is still rejected.
        if let Some((magic, _)) = dict.split_first_chunk::<4>()
            && u32::from_le_bytes(*magic) == ZSTD_MAGIC_DICTIONARY
        {
            return Err(invalid_dictionary());
        }
        return Ok(DictInfo {
            full_magic: false,
            dict_id: 0,
            content_offset: 0,
        });
    };
    let (chunks, _) = head.as_chunks::<4>();
    let magic = chunks[0];
    let dict_id_bytes = chunks[1];
    if u32::from_le_bytes(magic) == ZSTD_MAGIC_DICTIONARY {
        let content_offset = 8 + validate_full_header(rest)?;
        Ok(DictInfo {
            full_magic: true,
            dict_id: u32::from_le_bytes(dict_id_bytes),
            content_offset,
        })
    } else {
        Ok(DictInfo {
            full_magic: false,
            dict_id: 0,
            content_offset: 0,
        })
    }
}

/// Parses the entropy header of a full dictionary (magic + dictID excluded),
/// mirroring C `ZSTD_loadDEntropy`. Returns the error if the header is corrupt
/// or truncated, otherwise the offset of the content within `table` (after
/// the Huffman table, three `NCount` headers and the 12-byte repStartValue).
fn validate_full_header(table: &[u8]) -> Result<usize, Error> {
    use crate::decompress::compressed::fse_decode::parse_huffman_tree;
    use crate::decompress::fse::parse_ncount_body;

    // Huffman literals table (C: HUF_readDTableX2_wksp).
    let (_log, rest) = {
        let mut weights = Vec::new();
        let mut counter = Vec::new();
        parse_huffman_tree(table, &mut weights, &mut counter).map_err(|_| invalid_dictionary())?
    };
    let mut rest = rest;

    // Offcode NCount (C: MaxOff=31, OffFSELog=8).
    let (log, max_sv, consumed) =
        parse_ncount_body(rest, 31, &mut Vec::new()).map_err(|_| invalid_dictionary())?;
    if log > 8 || usize::from(max_sv) > 31 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // MatchLength NCount (C: MaxML=52, MLFSELog=9).
    let (log, max_sv, consumed) =
        parse_ncount_body(rest, 52, &mut Vec::new()).map_err(|_| invalid_dictionary())?;
    if log > 9 || usize::from(max_sv) > 52 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // LitLength NCount (C: MaxLL=35, LLFSELog=9).
    let (log, max_sv, consumed) =
        parse_ncount_body(rest, 35, &mut Vec::new()).map_err(|_| invalid_dictionary())?;
    if log > 9 || usize::from(max_sv) > 35 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // 12-byte repStartValue; content size is what remains after it.
    let Some((head, _)) = rest.split_first_chunk::<12>() else {
        return Err(invalid_dictionary());
    };
    let content_size = rest.len() - 12;
    let (chunks, _) = head.as_chunks::<4>();
    for arr4 in chunks {
        let rep = u32::from_le_bytes(*arr4);
        let rep_len = usize::try_from(rep).map_err(|_| invalid_dictionary())?;
        if rep == 0 || rep_len > content_size {
            return Err(invalid_dictionary());
        }
    }
    Ok(table.len() - rest.len() + 12)
}

/// Crate-internal dictionary state: raw bytes (borrowed or owned) or a
/// prepared `EncoderDictionary`/`DecoderDictionary` reference.
#[derive(Debug, Clone)]
pub(crate) enum DictState<'a> {
    Raw(Cow<'a, [u8]>),
    Prepared(&'a EncoderDictionary<'a>),
    DecoderPrepared(&'a DecoderDictionary<'a>),
}

/// Dictionary ID of a `DictState`: full-magic prepared dictionaries carry
/// their header ID; raw (and non-magic prepared) dictionaries are ID 0.
pub(crate) const fn dict_id_of(dict: &DictState<'_>) -> u32 {
    match dict {
        DictState::Prepared(d) => d.dict_id(),
        DictState::DecoderPrepared(d) => d.dict_id(),
        DictState::Raw(_) => 0,
    }
}

/// Borrowed dictionary set keyed by dictionary ID. ID 0 is a real key
/// (raw / ID-0 entries), not absence. Adding an entry with an ID already
/// present replaces the stored entry (last wins), mirroring C
/// `ZSTD_DDictHashSet_addDDict` / `emplaceDDict`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal dictionary-set used only by tests and the incremental core until B.3"
    )
)]
#[derive(Debug, Clone)]
pub(crate) struct DictSet<'a> {
    entries: Vec<&'a DictState<'a>>,
}

impl<'a> DictSet<'a> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn add(&mut self, dict: &'a DictState<'a>) {
        let id = dict_id_of(dict);
        if let Some(pos) = self.entries.iter().position(|e| dict_id_of(e) == id) {
            self.entries[pos] = dict;
        } else {
            self.entries.push(dict);
        }
    }

    pub(crate) fn get(&self, id: u32) -> Option<&'a DictState<'a>> {
        self.entries.iter().find(|e| dict_id_of(e) == id).copied()
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "DictSet::len used only by tests; production code uses get"
        )
    )]
    pub(crate) const fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Reference-window prefix from the dictionary: raw bytes verbatim; a prepared
/// full dictionary exposes only its content (after the entropy header), so
/// matches cannot reach the header tables.
pub(crate) fn dict_prefix<'a>(dict: &'a DictState<'a>) -> &'a [u8] {
    match dict {
        DictState::Raw(b) => b,
        DictState::Prepared(d) if d.full_magic() && d.content_offset() <= d.bytes().len() => {
            &d.bytes()[d.content_offset()..]
        }
        DictState::Prepared(d) => d.bytes(),
        DictState::DecoderPrepared(d)
            if d.full_magic() && d.content_offset() <= d.bytes().len() =>
        {
            &d.bytes()[d.content_offset()..]
        }
        DictState::DecoderPrepared(d) => d.bytes(),
    }
}
