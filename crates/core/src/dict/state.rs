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
pub struct DictInfo {
    /// Whether the dictionary has a full magic header.
    pub full_magic: bool,
    /// Dictionary ID from the header, or `0` for raw dictionaries.
    pub dict_id: u32,
    /// Offset of the dictionary content within the dict bytes (after the
    /// entropy header); `0` for raw-content dictionaries.
    pub content_offset: usize,
}

/// Validates dictionary bytes, mirroring C `ZSTD_DDict`/`ZSTD_CDict` load:
///
/// no magic -> rawContent (always accepted); magic -> fullDict (validated by
/// parsing the header: Huffman literals table, three FSE `NCount` headers
/// (offcode / matchLength / litLength) and the 12-byte repStartValue).
/// # Errors
///
/// Returns `Error::InvalidDictionary` when a full-magic dictionary header is corrupt or truncated.
pub fn validate(dict: &[u8]) -> Result<DictInfo, Error> {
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
pub enum DictState<'a> {
    /// Raw dictionary bytes, borrowed or owned.
    Raw(Cow<'a, [u8]>),
    /// A prepared encoder dictionary.
    Prepared(&'a EncoderDictionary<'a>),
    /// A prepared decoder dictionary.
    DecoderPrepared(&'a DecoderDictionary<'a>),
}

/// Dictionary ID of a `DictState`: full-magic prepared dictionaries carry
/// their header ID; raw (and non-magic prepared) dictionaries are ID 0.
#[must_use]
pub const fn dict_id_of(dict: &DictState<'_>) -> u32 {
    match dict {
        DictState::Prepared(d) => d.dict_id(),
        DictState::DecoderPrepared(d) => d.dict_id(),
        DictState::Raw(_) => 0,
    }
}

/// Borrowed dictionary set keyed by dictionary ID. ID 0 is a real key
///
/// (raw / ID-0 entries), not absence. Adding an entry with an ID already
/// present replaces the stored entry (last wins), mirroring C
/// `ZSTD_DDictHashSet_addDDict` / `emplaceDDict`.
#[derive(Debug, Clone)]
pub struct DictSet<'a> {
    entries: Vec<&'a DictState<'a>>,
}

impl<'a> DictSet<'a> {
    /// Creates an empty dictionary set.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Adds a dictionary, replacing any entry with the same ID.
    pub fn add(&mut self, dict: &'a DictState<'a>) {
        let id = dict_id_of(dict);
        if let Some(pos) = self.entries.iter().position(|e| dict_id_of(e) == id) {
            self.entries[pos] = dict;
        } else {
            self.entries.push(dict);
        }
    }

    /// Returns the dictionary registered under `id`, if any.
    #[must_use]
    pub fn get(&self, id: u32) -> Option<&'a DictState<'a>> {
        self.entries.iter().find(|e| dict_id_of(e) == id).copied()
    }

    /// Number of registered dictionaries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no dictionary is registered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for DictSet<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Entropy tables seeded from a full dictionary's header, mirroring C
/// `ZSTD_loadDEntropy`: Huffman weights plus LL/OF/ML FSE decoders and the
/// dict's repStartValue.
#[derive(Debug)]
pub struct DictEntropy {
    pub(crate) huf_weights: Vec<u8>,
    pub(crate) tables: crate::decompress::sequences::RepeatTables,
}

/// Builds the dict entropy from the bytes after the 8-byte magic + dictID
///
/// header, mirroring C `ZSTD_loadDEntropy` order: Huffman, then OFF
/// (MaxOff=31, log<=8), ML (MaxML=52, log<=9), LL (MaxLL=35, log<=9), then
/// the 12-byte reps (each != 0 and <= content size after the reps). All
/// failures map to `InvalidDictionary` (C `dictionary_corrupted`). The
/// `HuffmanDecoder::new` check rejects a `table_log` 12 Huffman tree, which
/// `parse_huffman_tree` alone accepts but the decoder caps at 11.
/// # Errors
///
/// Returns `Error::InvalidDictionary` when the entropy header is corrupt or truncated.
pub fn build_dict_entropy(table: &[u8]) -> Result<DictEntropy, Error> {
    use crate::common::RepStartType;
    use crate::decompress::compressed::fse_decode::parse_huffman_tree;
    use crate::decompress::fse::FseDecoder;
    use crate::decompress::fse::parse_ncount_body;
    use crate::decompress::huffman::HuffmanDecoder;
    use crate::decompress::sequences::{
        DecoderConfig, LITERALS_CONFIG, MATCH_CONFIG, OFFSETS_CONFIG,
    };

    fn build_fse(
        rest: &mut &[u8],
        max: u8,
        max_log: u8,
        config: &DecoderConfig,
    ) -> Result<FseDecoder, Error> {
        let mut counters = Vec::new();
        let (log, max_sv, consumed) =
            parse_ncount_body(rest, max, &mut counters).map_err(|_| invalid_dictionary())?;
        if log > max_log || usize::from(max_sv) > usize::from(max) {
            return Err(invalid_dictionary());
        }
        let n = usize::from(max_sv) + 1;
        if config.base.len() < n || config.bits.len() < n || counters.len() < n {
            return Err(invalid_dictionary());
        }
        let decoder = FseDecoder::new_with_base(
            log,
            max_sv,
            &counters[..n],
            &config.base[..n],
            &config.bits[..n],
        )
        .map_err(|_| invalid_dictionary())?;
        *rest = &rest[consumed..];
        Ok(decoder)
    }

    let mut weights = Vec::new();
    let mut counter = Vec::new();
    let (_log, rest) =
        parse_huffman_tree(table, &mut weights, &mut counter).map_err(|_| invalid_dictionary())?;
    HuffmanDecoder::new(&weights).map_err(|_| invalid_dictionary())?;
    let mut rest = rest;

    let offsets = build_fse(&mut rest, 31, 8, &OFFSETS_CONFIG)?;
    let match_ = build_fse(&mut rest, 52, 9, &MATCH_CONFIG)?;
    let literals = build_fse(&mut rest, 35, 9, &LITERALS_CONFIG)?;

    let Some((head, _)) = rest.split_first_chunk::<12>() else {
        return Err(invalid_dictionary());
    };
    let content_size = rest.len() - 12;
    let (chunks, _) = head.as_chunks::<4>();
    let mut rep: RepStartType = [0; 3];
    for (i, arr4) in chunks.iter().enumerate() {
        let r = u32::from_le_bytes(*arr4);
        let rep_len = usize::try_from(r).map_err(|_| invalid_dictionary())?;
        if r == 0 || rep_len > content_size {
            return Err(invalid_dictionary());
        }
        rep[i] = r;
    }
    Ok(DictEntropy {
        huf_weights: weights,
        tables: crate::decompress::sequences::RepeatTables {
            literals,
            offsets,
            match_,
            rep,
        },
    })
}

/// Full dictionary bytes for entropy seeding: only prepared dictionaries
/// with a magic header. `Raw` and non-magic prepared dicts have no entropy.
#[must_use]
pub const fn full_dict_bytes<'a>(dict: &'a DictState<'a>) -> Option<&'a [u8]> {
    match dict {
        DictState::Prepared(d) if d.full_magic() => Some(d.bytes()),
        DictState::DecoderPrepared(d) if d.full_magic() => Some(d.bytes()),
        _ => None,
    }
}

/// Reference-window prefix from the dictionary: raw bytes verbatim; a prepared
/// full dictionary exposes only its content (after the entropy header), so
/// matches cannot reach the header tables.
#[must_use]
pub fn dict_prefix<'a>(dict: &'a DictState<'a>) -> &'a [u8] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::{DecoderDictionary, EncoderDictionary};
    use std::assert_matches;

    fn fuz_dict_bytes() -> Vec<u8> {
        let mut d = vec![
            0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4,
            0, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
        ];
        d.extend_from_slice(&[0x41; 16]);
        d
    }

    #[test]
    fn build_dict_entropy_fuz_dict() {
        let dict = fuz_dict_bytes();
        let entropy = build_dict_entropy(&dict[8..]).unwrap();
        assert_eq!(entropy.huf_weights, vec![1, 1]);
        assert_eq!(entropy.tables.rep, [4, 4, 4]);
    }

    #[test]
    fn build_dict_entropy_truncated_reps_errors() {
        let dict = fuz_dict_bytes();
        // Entropy header is 20 bytes (8..28); cut inside the 12-byte reps.
        assert_matches!(
            build_dict_entropy(&dict[8..26]),
            Err(Error::InvalidDictionary)
        );
        assert_matches!(
            build_dict_entropy(&dict[8..27]),
            Err(Error::InvalidDictionary)
        );
    }

    #[test]
    fn build_dict_entropy_rep_zero_errors() {
        let mut dict = fuz_dict_bytes();
        dict[16..20].fill(0);
        assert_matches!(
            build_dict_entropy(&dict[8..]),
            Err(Error::InvalidDictionary)
        );
    }

    #[test]
    fn build_dict_entropy_rep_above_content_errors() {
        let mut dict = fuz_dict_bytes();
        dict[16..20].copy_from_slice(&17u32.to_le_bytes());
        assert_matches!(
            build_dict_entropy(&dict[8..]),
            Err(Error::InvalidDictionary)
        );
        // rep == content size (16) is allowed.
        dict[16..20].copy_from_slice(&16u32.to_le_bytes());
        assert!(build_dict_entropy(&dict[8..]).is_ok());
    }

    #[test]
    fn build_dict_entropy_truncated_huffman_errors() {
        assert_matches!(build_dict_entropy(&[0x80]), Err(Error::InvalidDictionary));
    }

    #[test]
    fn build_dict_entropy_bad_ncount_errors() {
        let mut dict = fuz_dict_bytes();
        dict[10] = 0x08; // first FSE byte: table log 13 > 12
        assert_matches!(
            build_dict_entropy(&dict[8..]),
            Err(Error::InvalidDictionary)
        );
    }

    #[test]
    fn build_dict_entropy_off_log_above_8_errors() {
        use crate::compress::fse::write_ncount_body;
        let mut entropy = vec![0x80, 0x10];
        let mut off = Vec::new();
        let mut n = vec![0i16; 32];
        n[0] = 512;
        write_ncount_body(&mut off, &n, 31, 9).unwrap();
        entropy.extend_from_slice(&off);
        entropy.extend_from_slice(&[0xf0, 0x03, 0xf0, 0x03]);
        for r in [4u32, 4, 4] {
            entropy.extend_from_slice(&r.to_le_bytes());
        }
        entropy.extend_from_slice(&[0x41; 16]);
        assert_matches!(build_dict_entropy(&entropy), Err(Error::InvalidDictionary));
    }

    #[test]
    fn build_dict_entropy_ml_log_above_9_errors() {
        use crate::compress::fse::write_ncount_body;
        let mut entropy = vec![0x80, 0x10, 0xf0, 0x03];
        let mut ml = Vec::new();
        let mut n = vec![0i16; 53];
        n[0] = 1024;
        write_ncount_body(&mut ml, &n, 52, 10).unwrap();
        entropy.extend_from_slice(&ml);
        entropy.extend_from_slice(&[0xf0, 0x03]);
        for r in [4u32, 4, 4] {
            entropy.extend_from_slice(&r.to_le_bytes());
        }
        entropy.extend_from_slice(&[0x41; 16]);
        assert_matches!(build_dict_entropy(&entropy), Err(Error::InvalidDictionary));
    }

    #[test]
    fn build_dict_entropy_huffman_table_log_12_errors() {
        // Weights parse (table log 12) but HuffmanDecoder caps at 11.
        let mut entropy = crate::test_util::direct_tree(&[12, 11, 10, 9, 8, 7, 6, 5, 4, 2, 1, 1]);
        entropy.extend_from_slice(&[0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03]);
        for r in [4u32, 4, 4] {
            entropy.extend_from_slice(&r.to_le_bytes());
        }
        entropy.extend_from_slice(&[0x41; 16]);
        assert_matches!(build_dict_entropy(&entropy), Err(Error::InvalidDictionary));
    }

    #[test]
    fn full_dict_bytes_only_for_full_magic_prepared() {
        let raw = DictState::Raw(Cow::Borrowed(b"raw"));
        assert_eq!(full_dict_bytes(&raw), None);
        let nonmagic = EncoderDictionary::try_copy(b"raw content", 3).unwrap();
        assert_eq!(full_dict_bytes(&DictState::Prepared(&nonmagic)), None);
        let dict = fuz_dict_bytes();
        let prepared = EncoderDictionary::try_new(&dict, 3).unwrap();
        assert_eq!(
            full_dict_bytes(&DictState::Prepared(&prepared)),
            Some(&dict[..])
        );
        let decoder = DecoderDictionary::try_new(&dict).unwrap();
        assert_eq!(
            full_dict_bytes(&DictState::DecoderPrepared(&decoder)),
            Some(&dict[..])
        );
    }
}
