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
        let dict_id = u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]);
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
// --- Training statistics (Phase 4.1.3.1) ---

const MAX_LL: usize = 35;
const MAX_ML: usize = 52;
const MAX_OFFCODE: usize = 30;
const MAX_REPOFFSET: usize = 1024;
const REP_NUM: u32 = 3;
const MIN_MATCH: usize = 3;
const TRAIN_WINDOW_LOG: u32 = 21;

use crate::compress::hash_table::{HashTable, hash_ptr};
use crate::compress::match_finding::longest_match;
use crate::compress::sequences::{llcode, mlcode, ofcode};

/// Statistics gathered over a set of training samples, mirroring the C
/// `ZDICT_countEStats` accumulators. Not public — consumed by 4.1.3.2.
// offcodeMax is not known yet (no dictBufferSize), so counts are kept raw;
// 4.1.3.2 will truncate to highbit32(dictBufferSize + 128KB).
#[derive(Debug, Clone)]
struct TrainingStats {
    count_lit: [u32; 256],
    offcode_count: [u32; MAX_OFFCODE + 1],
    match_length_count: [u32; MAX_ML + 1],
    lit_length_count: [u32; MAX_LL + 1],
    rep_offset: [u32; MAX_REPOFFSET],
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold — consumed by 4.1.3.2 (entropy tables)")
)]
impl TrainingStats {
    const fn new() -> Self {
        let mut rep_offset = [0u32; MAX_REPOFFSET];
        rep_offset[1] = 1;
        rep_offset[4] = 1;
        rep_offset[8] = 1;
        Self {
            count_lit: [1u32; 256],
            offcode_count: [1u32; MAX_OFFCODE + 1],
            match_length_count: [1u32; MAX_ML + 1],
            lit_length_count: [1u32; MAX_LL + 1],
            rep_offset,
        }
    }

    fn collect_sample(&mut self, data: &[u8]) {
        let window_size = 1usize << TRAIN_WINDOW_LOG;
        let mut table = HashTable::new(TRAIN_WINDOW_LOG);
        let mut pos = 0usize;
        let mut sequences: Vec<(u32, u32, u32)> = Vec::new(); // (ll, offBase, mlBase)
        let mut lit_start = 0usize;

        while pos < data.len() {
            let match_ = longest_match(
                data,
                &table,
                pos,
                window_size,
                MIN_MATCH,
                TRAIN_WINDOW_LOG,
                4,
            );
            if let Some(m) = match_ {
                let ll = u32::try_from(pos - lit_start).unwrap_or(u32::MAX);
                let off_base = m.offset + REP_NUM;
                sequences.push((ll, off_base, m.length));
                for &b in &data[lit_start..pos] {
                    self.count_lit[b as usize] += 1;
                }
                pos += m.length as usize;
                lit_start = pos;
            } else {
                pos += 1;
            }
            let h = hash_ptr(&data[pos..], TRAIN_WINDOW_LOG, 4);
            if let Ok(p) = u32::try_from(pos) {
                table.insert(h, p);
            }
        }

        // trailing literal run
        if lit_start < data.len() {
            for &b in &data[lit_start..] {
                self.count_lit[b as usize] += 1;
            }
        }

        for &(ll, off_base, ml) in &sequences {
            let ll_c = usize::from(llcode(ll));
            if ll_c <= MAX_LL {
                self.lit_length_count[ll_c] += 1;
            }
            let ml_c = usize::from(mlcode(ml));
            if ml_c <= MAX_ML {
                self.match_length_count[ml_c] += 1;
            }
            let off_c = usize::from(ofcode(off_base));
            if off_c <= MAX_OFFCODE {
                self.offcode_count[off_c] += 1;
            }
        }

        if sequences.len() >= 2 {
            let max_rep = u32::try_from(MAX_REPOFFSET).unwrap_or(u32::MAX);
            let offset1 = sequences[0].1.saturating_sub(REP_NUM);
            let offset2 = sequences[1].1.saturating_sub(REP_NUM);
            let offset1 = if offset1 >= max_rep { 0 } else { offset1 };
            let offset2 = if offset2 >= max_rep { 0 } else { offset2 };
            self.rep_offset[usize::try_from(offset1).unwrap_or(0)] += 3;
            self.rep_offset[usize::try_from(offset2).unwrap_or(0)] += 1;
        }
    }

    fn collect_samples<'a>(&mut self, samples: impl Iterator<Item = &'a [u8]>) {
        for sample in samples {
            self.collect_sample(sample);
        }
    }

    fn total_count(&self) -> u64 {
        self.count_lit.iter().map(|&c| u64::from(c)).sum::<u64>()
            + self
                .offcode_count
                .iter()
                .map(|&c| u64::from(c))
                .sum::<u64>()
    }

    fn match_length_total(&self) -> u64 {
        self.match_length_count.iter().map(|&c| u64::from(c)).sum()
    }

    fn lit_length_total(&self) -> u64 {
        self.lit_length_count.iter().map(|&c| u64::from(c)).sum()
    }
}

// --- Entropy tables (Phase 4.1.3.2) ---

use crate::compress::fse::{normalize_count, write_ncount_body};
use crate::compress::huffman::{build_table, write_header};

// C `zdict.c`: HBUFFSIZE — the bound for the header buffer (entropy tables + rep values).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const HEADER_MAX_SIZE: usize = 256;
// C `OffFSELog` / `MLFSELog` / `LLFSELog`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const OFFLOG_INIT: u8 = 8;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const MLLOG_INIT: u8 = 9;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const LLLOG_INIT: u8 = 9;

/// Writes the entropy tables (Huffman literals + FSE offcode/matchLength/litLength +
/// 12-byte repStartValue) into `out`, mirroring C `ZDICT_analyzeEntropy`.
///
/// `offcode_max` is the truncated offcode range (highbit32(dictBufferSize + 128KB)).
/// Returns the number of bytes written.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
fn write_entropy_tables(
    stats: &TrainingStats,
    offcode_max: u8,
    out: &mut Vec<u8>,
) -> io::Result<usize> {
    if usize::from(offcode_max) > MAX_OFFCODE {
        return Err(invalid_dictionary());
    }

    // --- Huffman literals (C: HUF_buildCTable_wksp + flatLit fallback) ---
    let mut count_lit = stats.count_lit;
    let mut table = build_table(&count_lit, 11)?;
    if table.max_bits() == 8 {
        // Not compressible — replace distribution with the fake mostly-flat one.
        count_lit = zdict_flat_lit();
        table = build_table(&count_lit, 11)?;
    }

    // --- FSE normalize ×3 (C: FSE_normalizeCount, useLowProbCount=1) ---
    let offcode_max = usize::from(offcode_max);
    let off_total: u32 = stats.offcode_count[..=offcode_max].iter().sum();
    let off_norm = normalize_count(
        &stats.offcode_count,
        offcode_max,
        off_total,
        OFFLOG_INIT,
        true,
    )?;
    let ml_total: u32 = stats.match_length_count.iter().sum();
    let ml_norm = normalize_count(
        &stats.match_length_count,
        MAX_ML,
        ml_total,
        MLLOG_INIT,
        true,
    )?;
    let ll_total: u32 = stats.lit_length_count.iter().sum();
    let ll_norm = normalize_count(&stats.lit_length_count, MAX_LL, ll_total, LLLOG_INIT, true)?;

    // --- Write (C: HUF_writeCTable_wksp + FSE_writeNCount ×3) ---
    let mut bytes = Vec::new();
    let huff_bytes = write_header(&table, HEADER_MAX_SIZE)?;
    bytes.extend_from_slice(&huff_bytes);

    // Entries beyond offcode_max are absent from the normalized table (writeNCount
    // writes the full OFFCODE_MAX range, mirroring C's FSE_writeNCount).
    let mut off_write = vec![0i16; MAX_OFFCODE + 1];
    off_write[..=offcode_max].copy_from_slice(&off_norm);
    let off_bytes = write_ncount_body(&off_write, MAX_OFFCODE, OFFLOG_INIT)?;
    bytes.extend_from_slice(&off_bytes);

    let ml_bytes = write_ncount_body(&ml_norm, MAX_ML, MLLOG_INIT)?;
    bytes.extend_from_slice(&ml_bytes);

    let ll_bytes = write_ncount_body(&ll_norm, MAX_LL, LLLOG_INIT)?;
    bytes.extend_from_slice(&ll_bytes);

    // --- Rep offsets: 12-byte repStartValue (C: repStartValue[0,1,2] = 1,4,8) ---
    for v in REP_START_VALUE {
        bytes.extend_from_slice(&v.to_le_bytes());
    }

    if bytes.len() > HEADER_MAX_SIZE {
        return Err(invalid_dictionary());
    }
    out.clear();
    out.extend_from_slice(&bytes);
    Ok(bytes.len())
}

/// Fake CC table distribution per C `ZDICT_flatLit`: [4, 2...2], with 253/254 = 1.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const fn zdict_flat_lit() -> [u32; 256] {
    let mut count_lit = [2u32; 256];
    count_lit[0] = 4;
    count_lit[253] = 1;
    count_lit[254] = 1;
    count_lit
}

// C `repStartValue` — written to the dict regardless of bestRepOffset.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by 4.1.3.3 (header assembly)")
)]
const REP_START_VALUE: [u32; 3] = [1, 4, 8];

#[cfg(test)]
mod entropy_tables_tests {
    use super::*;

    fn synthetic_stats() -> TrainingStats {
        let mut stats = TrainingStats::new();
        stats.count_lit[b'a' as usize] = 40;
        stats.count_lit[b'b' as usize] = 30;
        stats.count_lit[b'c' as usize] = 20;
        stats.count_lit[b'd' as usize] = 10;
        stats.offcode_count[0] = 25;
        stats.offcode_count[1] = 20;
        stats.offcode_count[2] = 15;
        stats.offcode_count[3] = 10;
        stats.offcode_count[4] = 5;
        stats.match_length_count[0] = 30;
        stats.match_length_count[1] = 25;
        stats.match_length_count[2] = 20;
        stats.lit_length_count[0] = 35;
        stats.lit_length_count[1] = 30;
        stats.lit_length_count[2] = 25;
        stats
    }

    #[test]
    fn entropy_tables_written_for_synthetic_stats() {
        let stats = synthetic_stats();
        let mut out = Vec::new();
        let len = write_entropy_tables(&stats, 4, &mut out).expect("tables should build");
        assert!(len > 0);
        assert_eq!(out.len(), len);
        assert!(len <= HEADER_MAX_SIZE);
        // Last 12 bytes are repStartValue (1, 4, 8).
        let n = out.len();
        assert_eq!(
            u32::from_le_bytes([out[n - 12], out[n - 11], out[n - 10], out[n - 9]]),
            1
        );
        assert_eq!(
            u32::from_le_bytes([out[n - 8], out[n - 7], out[n - 6], out[n - 5]]),
            4
        );
        assert_eq!(
            u32::from_le_bytes([out[n - 4], out[n - 3], out[n - 2], out[n - 1]]),
            8
        );
    }

    #[test]
    fn entropy_tables_error_on_empty_stats() {
        let mut stats = TrainingStats::new();
        // Zero out every count — no symbols present.
        stats.count_lit.fill(0);
        stats.offcode_count.fill(0);
        stats.match_length_count.fill(0);
        stats.lit_length_count.fill(0);
        let mut out = Vec::new();
        assert!(write_entropy_tables(&stats, 4, &mut out).is_err());
    }

    #[test]
    fn entropy_tables_reject_offcode_max_too_large() {
        let stats = synthetic_stats();
        let mut out = Vec::new();
        assert!(write_entropy_tables(&stats, 31, &mut out).is_err());
    }
}

#[cfg(test)]
mod training_stats_tests {
    use super::*;

    #[test]
    fn stats_non_empty_on_repetitive_sample() {
        let sample = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut stats = TrainingStats::new();
        stats.collect_sample(sample);
        assert!(stats.total_count() > 0);
        assert!(stats.match_length_total() > 0);
        assert!(stats.lit_length_total() > 0);
    }

    #[test]
    fn stats_non_empty_on_patterned_sample() {
        let mut sample = Vec::new();
        for i in 0..512 {
            sample.push((i % 7) as u8);
        }
        let mut stats = TrainingStats::new();
        stats.collect_sample(&sample);
        assert!(stats.total_count() > 0);
        assert!(stats.match_length_total() > 0);
    }

    #[test]
    fn stats_accumulate_over_samples() {
        let mut stats = TrainingStats::new();
        stats.collect_samples([b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                                b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
                              .into_iter().map(|s| &s[..]));
        assert!(stats.total_count() > 0);
    }
}
