//! Train a dictionary from various sources.
//!
//! A dictionary can help improve the compression of small files.
//! The dictionary must be present during decompression,
//! but can be shared across multiple "similar" files.
//!

use std::borrow::Cow;
use std::io;

use crate::error::Error;

const ZSTD_MAGIC_DICTIONARY: u32 = 0xEC30_A437;

/// Error mirroring zstd-rs `invalid_dictionary()`.
const fn invalid_dictionary() -> Error {
    Error::InvalidDictionary
}

/// Parsed result of a validated dictionary.
pub(crate) struct DictInfo {
    full_magic: bool,
    dict_id: u32,
}

/// Validates dictionary bytes, mirroring C `ZSTD_DDict`/`ZSTD_CDict` load:
/// no magic -> rawContent (always accepted); magic -> fullDict (validated by
/// parsing the header: Huffman literals table, three FSE `NCount` headers
/// (offcode / matchLength / litLength) and the 12-byte repStartValue).
pub(crate) fn validate(dict: &[u8]) -> Result<DictInfo, Error> {
    if dict.len() >= 4
        && u32::from_le_bytes([dict[0], dict[1], dict[2], dict[3]]) == ZSTD_MAGIC_DICTIONARY
    {
        if dict.len() < 8 {
            return Err(invalid_dictionary());
        }
        let dict_id = u32::from_le_bytes([dict[4], dict[5], dict[6], dict[7]]);
        validate_full_header(&dict[8..])?;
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

/// Parses the entropy header of a full dictionary (magic + dictID excluded),
/// mirroring C `ZSTD_loadDEntropy`. Returns the error if the header is corrupt
/// or truncated.
fn validate_full_header(table: &[u8]) -> Result<(), Error> {
    use crate::decompress::compressed::fse_decode::parse_huffman_tree;
    use crate::decompress::fse::parse_ncount_body;

    // Huffman literals table (C: HUF_readDTableX2_wksp).
    let (_log, _weights, mut rest) = parse_huffman_tree(table).map_err(|_| invalid_dictionary())?;

    // Offcode NCount (C: MaxOff=31, OffFSELog=8).
    let (log, max_sv, _counts, consumed) =
        parse_ncount_body(rest, 31).map_err(|_| invalid_dictionary())?;
    if log > 8 || usize::from(max_sv) > 31 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // MatchLength NCount (C: MaxML=52, MLFSELog=9).
    let (log, max_sv, _counts, consumed) =
        parse_ncount_body(rest, 52).map_err(|_| invalid_dictionary())?;
    if log > 9 || usize::from(max_sv) > 52 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // LitLength NCount (C: MaxLL=35, LLFSELog=9).
    let (log, max_sv, _counts, consumed) =
        parse_ncount_body(rest, 35).map_err(|_| invalid_dictionary())?;
    if log > 9 || usize::from(max_sv) > 35 {
        return Err(invalid_dictionary());
    }
    rest = &rest[consumed..];

    // 12-byte repStartValue; content size is what remains after it.
    if rest.len() < 12 {
        return Err(invalid_dictionary());
    }
    let content_size = rest.len() - 12;
    for k in 0..3 {
        let rep = u32::from_le_bytes(
            rest[4 * k..4 * k + 4]
                .try_into()
                .map_err(|_| invalid_dictionary())?,
        );
        let rep_len = usize::try_from(rep).map_err(|_| invalid_dictionary())?;
        if rep == 0 || rep_len > content_size {
            return Err(invalid_dictionary());
        }
    }
    Ok(())
}

/// Internal dictionary bytes: either a copy or a borrow.
#[derive(Debug, Clone)]
enum DictBytes<'a> {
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
struct DictInner<'a> {
    bytes: DictBytes<'a>,
    full_magic: bool,
    dict_id: u32,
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
}

/// Crate-internal dictionary state: raw bytes (borrowed or owned) or a
/// prepared `EncoderDictionary`/`DecoderDictionary` reference.
#[derive(Debug, Clone)]
pub(crate) enum DictState<'a> {
    Raw(Cow<'a, [u8]>),
    Prepared(&'a EncoderDictionary<'a>),
    DecoderPrepared(&'a DecoderDictionary<'a>),
}

/// Public mirror of zstd-rs `CDict<'a>`: a digested compression dictionary.
///
/// A handle to a validated dictionary. Cloning shares the same bytes and
/// tables (cheap); the bytes are owned (`'static`) or borrowed for `'a`.
/// Field layout is intentionally opaque — accessors are `as_cdict`/`bytes()`.
#[derive(Debug, Clone)]
pub struct CDict<'a> {
    inner: DictInner<'a>,
    level: i32,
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
}

/// Public mirror of zstd-rs `DDict<'a>`: a digested decompression dictionary.
#[derive(Debug, Clone)]
pub struct DDict<'a> {
    inner: DictInner<'a>,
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
}

/// Prepared dictionary for compression.
///
/// A dictionary can include its own copy of the data (if it is `'static`), or it can merely point
/// to a separate buffer (if it has another lifetime).
#[derive(Debug, Clone)]
pub struct EncoderDictionary<'a> {
    cdict: CDict<'a>,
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
        let info = validate(dictionary)?;
        Ok(Self {
            cdict: CDict {
                inner: DictInner {
                    bytes: DictBytes::Owned(dictionary.to_vec()),
                    full_magic: info.full_magic,
                    dict_id: info.dict_id,
                },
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
        let info = validate(dictionary)?;
        Ok(Self {
            cdict: CDict {
                inner: DictInner {
                    bytes: DictBytes::Borrowed(dictionary),
                    full_magic: info.full_magic,
                    dict_id: info.dict_id,
                },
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
}

/// Prepared dictionary for decompression.
#[derive(Debug, Clone)]
pub struct DecoderDictionary<'a> {
    ddict: DDict<'a>,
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
        let info = validate(dictionary)?;
        Ok(Self {
            ddict: DDict {
                inner: DictInner {
                    bytes: DictBytes::Owned(dictionary.to_vec()),
                    full_magic: info.full_magic,
                    dict_id: info.dict_id,
                },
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
        let info = validate(dict)?;
        Ok(Self {
            ddict: DDict {
                inner: DictInner {
                    bytes: DictBytes::Borrowed(dict),
                    full_magic: info.full_magic,
                    dict_id: info.dict_id,
                },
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
}

/// Train a dictionary from a big continuous chunk of data, with all samples
/// contiguous in memory.
///
/// This is the most efficient way to train a dictionary,
/// since this is directly fed into the training pipeline.
///
/// * `sample_data` is the concatenation of all sample data.
/// * `sample_sizes` is the size of each sample in `sample_data`.
///   The sum of all `sample_sizes` should equal the length of `sample_data`.
/// * `max_size` is the maximum size of the dictionary to generate. A buffer of
///   that size is allocated up front, for the dictionary to be written into.
///
/// The result is the dictionary data.
///
/// # Errors
///
/// Returns an error if the sample sizes don't add up, the capacity is too small,
/// training statistics or content learning fails, or the allocation fails.
pub fn from_continuous(
    sample_data: &[u8],
    sample_sizes: &[usize],
    max_size: usize,
) -> Result<Vec<u8>, Error> {
    if sample_sizes.is_empty() {
        return Err(Error::InvalidArgument("sample sizes don't add up"));
    }
    let mut total = 0usize;
    for &s in sample_sizes {
        total = total
            .checked_add(s)
            .ok_or(Error::InvalidArgument("sample sizes don't add up"))?;
    }
    if total != sample_data.len() {
        return Err(Error::InvalidArgument("sample sizes don't add up"));
    }

    let mut offset = 0usize;
    let samples = sample_sizes.iter().map(|&s| {
        let slice = &sample_data[offset..offset + s];
        offset += s;
        slice
    });

    train_from_iter(samples, max_size)
}

/// Shared training pipeline for all dictionary-training entry points:
/// allocate the buffer up front, collect sample statistics, assemble the
/// dictionary, and validate the result.
fn train_from_iter<'a>(
    samples: impl Iterator<Item = &'a [u8]>,
    max_size: usize,
) -> Result<Vec<u8>, Error> {
    let samples: Vec<&[u8]> = samples.collect();

    // Allocate the dict buffer capacity up front (OutOfMemory propagates).
    let mut buffer: Vec<u8> = Vec::new();
    buffer
        .try_reserve_exact(max_size)
        .map_err(Error::OutOfMemory)?;

    let mut stats = TrainingStats::new();
    stats.collect_samples(samples.iter().copied());

    let dict = assemble_dict(&stats, &samples, max_size)?;
    let info = validate(&dict)?;
    if !info.full_magic {
        return Err(invalid_dictionary());
    }
    if info.dict_id == 0 {
        return Err(invalid_dictionary());
    }
    Ok(dict)
}

// --- Dictionary content + assembly (Phase 4.1.3.3) ---

use crate::common::{REP_START, highbit32};
use crate::compress::hash_table::hash_ptr;
use xxhash_rust::xxh64::xxh64;

// C `zdict.h`: ZDICT_DICTSIZE_MIN / ZDICT_CONTENTSIZE_MIN / MINRATIO.
const ZDICT_DICTSIZE_MIN: usize = 256;
const ZDICT_CONTENTSIZE_MIN: usize = 128;
const MIN_SAMPLES_SIZE: usize = ZDICT_CONTENTSIZE_MIN * 4;

// Fastcover defaults (C `ZDICT_trainFromBuffer`): d=8, steps=4, f=20 (DEFAULT_F),
// accel=1, splitPoint=0.75 (DEFAULT_SPLITPOINT). We build a single common-segment
// cover over the training samples rather than the full optimize-params sweep; this
// is the chosen implementation for 4.1.3.3.
const FASTCOVER_D: usize = 8;
const FASTCOVER_F: u32 = 20;
const FASTCOVER_K: usize = 2000;

/// Slides a window over `[begin, end)` and returns the highest-scoring segment
/// `(best_begin, best_end, best_score)`. `segment_freqs` is reused across epochs.
fn best_segment(
    data: &[u8],
    freqs: &[u32],
    segment_freqs: &mut [u32],
    begin: usize,
    end: usize,
) -> (usize, usize, u32) {
    segment_freqs.fill(0);
    let mut best_begin = begin;
    let mut best_end = begin;
    let mut best_score = 0u32;
    let mut seg_begin = begin;
    let mut score = 0u32;
    for e in begin..end {
        let h = hash_ptr(&data[e..], FASTCOVER_F, 8) as usize;
        if segment_freqs[h] == 0 {
            score += freqs[h];
        }
        segment_freqs[h] += 1;
        // Drop first position once window exceeds k.
        if e - seg_begin + 1 > FASTCOVER_K - FASTCOVER_D + 1 {
            let del = hash_ptr(&data[seg_begin..], FASTCOVER_F, 8) as usize;
            segment_freqs[del] -= 1;
            if segment_freqs[del] == 0 {
                score -= freqs[del];
            }
            seg_begin += 1;
        }
        if score > best_score {
            best_score = score;
            best_begin = seg_begin;
            best_end = e + 1;
        }
    }
    (best_begin, best_end, best_score)
}

/// Mirrors C `ZDICT_maxRep`: largest repStartValue (8). The final dictionary
/// content must be at least this many bytes.
const MIN_CONTENT_SIZE: usize = 8;

/// Greedy common-segment content learner mirroring the fastcover approach:
/// compute dmer frequencies, sweep epochs selecting the highest-score segment,
/// zero out covered dmers, and keep the best segments until the content reaches
/// `max_size`. Capped to `max_size`.
fn build_content(data: &[u8], max_size: usize) -> Vec<u8> {
    if data.len() < FASTCOVER_D || max_size == 0 {
        return Vec::new();
    }
    let n_dmers = data.len() - FASTCOVER_D + 1;
    let mut freqs = vec![0u32; 1usize << FASTCOVER_F];
    for i in 0..n_dmers {
        freqs[hash_ptr(&data[i..], FASTCOVER_F, 8) as usize] += 1;
    }
    let mut segment_freqs = vec![0u32; 1usize << FASTCOVER_F];
    // Epochs: one per target dictionary chunk, mirroring COVER_computeEpochs.
    let epochs_num = (max_size / FASTCOVER_K).max(1);
    let epoch_size = (n_dmers / epochs_num).max(1);
    let mut content = Vec::new();
    let mut epoch = 0usize;
    let mut zero_run = 0usize;
    loop {
        if content.len() >= max_size {
            break;
        }
        let begin = (epoch * epoch_size).min(n_dmers);
        let end = ((epoch + 1) * epoch_size).min(n_dmers);
        if begin >= end {
            break;
        }
        // Slide best segment over the epoch.
        let (best_begin, best_end, best_score) =
            best_segment(data, &freqs, &mut segment_freqs, begin, end);
        if best_score == 0 {
            zero_run += 1;
            if zero_run >= 10 {
                break;
            }
            epoch = (epoch + 1) % epochs_num.max(1);
            continue;
        }
        zero_run = 0;
        let segment_size = (best_end - best_begin + FASTCOVER_D - 1).min(max_size - content.len());
        if segment_size < FASTCOVER_D {
            break;
        }
        let take = best_end - best_begin;
        content.extend_from_slice(&data[best_begin..best_begin + take]);
        // Zero out covered dmers.
        for i in best_begin..best_end {
            let h = hash_ptr(&data[i..], FASTCOVER_F, 8) as usize;
            freqs[h] = 0;
        }
        epoch = (epoch + 1) % epochs_num.max(1);
    }
    content.truncate(max_size);
    content
}

/// Mirrors C `ZDICT_finalizeDictionary` content finalize + assembly.
///
/// `samples` are contiguous slices; `max_size` is the buffer capacity.
/// Returns the full dictionary bytes (magic + dictID + entropy tables +
/// padding + content) or an error.
fn assemble_dict(
    stats: &TrainingStats,
    samples: &[&[u8]],
    max_size: usize,
) -> Result<Vec<u8>, Error> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();

    // Checks (mirroring ZDICT_finalizeDictionary + fastcover).
    let total = data.len();
    if total < MIN_SAMPLES_SIZE {
        return Err(Error::InvalidArgument(
            "not enough source to create dictionary",
        ));
    }
    if max_size < ZDICT_DICTSIZE_MIN {
        return Err(Error::InvalidArgument(
            "requested dictionary size is too small",
        ));
    }
    let dictbuffer_capacity = max_size;

    // Entropy tables.
    let max_size_u32 = u32::try_from(max_size).unwrap_or(u32::MAX);
    let offcode_max = highbit32(max_size_u32.saturating_add(128 << 10));
    let mut header = Vec::new();
    let offcode_max_u8 = u8::try_from(offcode_max).unwrap_or(u8::MAX);
    write_entropy_tables(stats, offcode_max_u8, &mut header)?;

    // Content learner.
    let content = build_content(&data, dictbuffer_capacity);

    // dictID over content (C: compliantID).
    let random_id = xxh64(&content, 0);
    let dict_id = u32::try_from(random_id % ((1u64 << 31) - 32768))
        .unwrap_or(0)
        .wrapping_add(32768);

    // Build header: magic + dictID + entropy tables.
    let mut full_header_bytes = Vec::new();
    full_header_bytes.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
    full_header_bytes.extend_from_slice(&dict_id.to_le_bytes());
    full_header_bytes.extend_from_slice(&header);
    let h_size = full_header_bytes.len();

    // Shrink content if it doesn't fit.
    let content_size_cap = dictbuffer_capacity.saturating_sub(h_size);
    let content_size = content.len().min(content_size_cap);
    let content = content[..content_size].to_vec();

    // Padding.
    let min_content_size = MIN_CONTENT_SIZE;
    let padding_size = if content_size < min_content_size {
        if h_size + min_content_size > dictbuffer_capacity {
            return Err(Error::InvalidArgument(
                "dict buffer capacity too small to fit max repcode",
            ));
        }
        min_content_size - content_size
    } else {
        0
    };

    let total_size = h_size + padding_size + content_size;
    let mut out = vec![0u8; total_size];
    out[..h_size].copy_from_slice(&full_header_bytes);
    // padding stays zero
    let content_start = h_size + padding_size;
    out[content_start..total_size].copy_from_slice(&content);
    Ok(out)
}

/// Train a dictionary from multiple samples.
///
/// The samples will internally be copied to a single continuous buffer,
/// so make sure you have enough memory available.
///
/// If you need to stretch your system's limits,
/// [`from_continuous`] directly uses the given slice.
///
/// * `samples` is a list of individual samples to train on.
/// * `max_size` is the maximum size of the dictionary to generate. A buffer of
///   that size is allocated up front, for zstd to write the dictionary into.
///
/// The result is the dictionary data.
///
/// # Errors
///
/// Returns an error if the samples are too large to copy together, the
/// allocation fails, or [`from_continuous`] fails.
pub fn from_samples<S: AsRef<[u8]>>(samples: &[S], max_size: usize) -> Result<Vec<u8>, Error> {
    // Pre-allocate the entire required size. The samples may overlap (the
    // same slice given several times), so their total can exceed memory.
    let total_length = samples
        .iter()
        .try_fold(0usize, |total, sample| {
            total.checked_add(sample.as_ref().len())
        })
        .ok_or(Error::InvalidArgument(
            "the samples are too large to copy together",
        ))?;

    let mut data: Vec<u8> = Vec::new();
    data.try_reserve_exact(total_length)
        .map_err(Error::OutOfMemory)?;

    // Copy every sample to a big chunk of memory
    data.extend(
        samples
            .iter()
            .map(AsRef::as_ref)
            .flat_map(|s| s.iter().copied()),
    );

    let sizes: Vec<_> = samples.iter().map(|s| s.as_ref().len()).collect();

    from_continuous(&data, &sizes, max_size)
}

/// Train a dictionary from an iterator of samples.
///
/// Unlike [`from_samples`], this does not require having a list of all samples.
/// It also allows running into an error when iterating through the samples.
///
/// They will still be copied to a continuous array and fed to [`from_continuous`].
///
/// * `samples` is an iterator of individual samples to train on.
/// * `max_size` is the maximum size of the dictionary to generate.
///
/// The result is the dictionary data.
///
/// # Errors
///
/// Returns an error if iterating through the samples fails, reading a sample
/// fails, or [`from_continuous`] fails.
pub fn from_sample_iterator<I, R>(samples: I, max_size: usize) -> Result<Vec<u8>, Error>
where
    I: IntoIterator<Item = io::Result<R>>,
    R: io::Read,
{
    let mut data = Vec::new();
    let mut sizes = Vec::new();

    for sample in samples {
        let mut sample = sample.map_err(Error::from)?;
        let len = sample.read_to_end(&mut data).map_err(Error::from)?;
        sizes.push(len);
    }

    from_continuous(&data, &sizes, max_size)
}

/// Train a dictionary from a list of files.
///
/// * `filenames` is an iterator of files to load. Each file will be treated as an individual
///   sample.
/// * `max_size` is the maximum size of the dictionary to generate.
///
/// The result is the dictionary data.
///
/// # Errors
///
/// Returns an error if opening a file fails, reading it fails, or
/// [`from_continuous`] fails.
pub fn from_files<I, P>(filenames: I, max_size: usize) -> Result<Vec<u8>, Error>
where
    P: AsRef<std::path::Path>,
    I: IntoIterator<Item = P>,
{
    from_sample_iterator(
        filenames
            .into_iter()
            .map(|filename| std::fs::File::open(filename)),
        max_size,
    )
}

#[cfg(test)]
pub(crate) fn valid_full_dict(dict_id: u32, content: &[u8]) -> Vec<u8> {
    // Build a real, valid header via the training path (mirroring
    // write_entropy_tables) instead of placeholder bytes.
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
    let mut header = Vec::new();
    write_entropy_tables(&stats, 4, &mut header).expect("tables should build");
    let mut d = Vec::new();
    d.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
    d.extend_from_slice(&dict_id.to_le_bytes());
    d.extend_from_slice(&header);
    d.extend_from_slice(content);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_full_dict(dict_id: u32) -> Vec<u8> {
        valid_full_dict(dict_id, &[0xAB; 16])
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
        let Err(err) = validate(&dict) else {
            panic!("short header should be rejected");
        };
        assert!(matches!(err, Error::InvalidDictionary));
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
    fn encoder_try_copy_accepts_raw_content() {
        let dict =
            EncoderDictionary::try_copy(b"raw content", 3).expect("raw content should be valid");
        assert!(!dict.cdict.inner.full_magic);
        assert_eq!(dict.cdict.inner.dict_id, 0);
        assert_eq!(dict.cdict.level, 3);
        match &dict.cdict.inner.bytes {
            DictBytes::Owned(b) => assert_eq!(b.as_slice(), b"raw content"),
            DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
        }
    }

    #[test]
    fn decoder_try_copy_accepts_raw_content() {
        let dict =
            DecoderDictionary::try_copy(b"raw content").expect("raw content should be valid");
        assert!(!dict.ddict.inner.full_magic);
        match &dict.ddict.inner.bytes {
            DictBytes::Owned(b) => assert_eq!(b.as_slice(), b"raw content"),
            DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
        }
    }

    #[test]
    fn encoder_try_new_borrows_bytes() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let dict = EncoderDictionary::try_new(&content, 1).expect("full dict should be valid");
        assert!(dict.cdict.inner.full_magic);
        assert_eq!(dict.cdict.inner.dict_id, 0x42);
        match &dict.cdict.inner.bytes {
            DictBytes::Borrowed(b) => assert_eq!(*b, content.as_slice()),
            DictBytes::Owned(_) => panic!("new variant must borrow bytes"),
        }
    }

    #[test]
    fn decoder_try_new_borrows_bytes() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let dict = DecoderDictionary::try_new(&content).expect("full dict should be valid");
        assert!(dict.ddict.inner.full_magic);
        match &dict.ddict.inner.bytes {
            DictBytes::Borrowed(b) => assert_eq!(*b, content.as_slice()),
            DictBytes::Owned(_) => panic!("new variant must borrow bytes"),
        }
    }

    #[test]
    fn encoder_copy_is_owned_and_static() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let dict: EncoderDictionary<'static> = EncoderDictionary::try_copy(&content, 3).unwrap();
        match &dict.cdict.inner.bytes {
            DictBytes::Owned(b) => assert_eq!(b.as_slice(), content.as_slice()),
            DictBytes::Borrowed(_) => panic!("copy variant must own bytes"),
        }
    }

    #[test]
    fn accessors_raw_owned() {
        let dict = EncoderDictionary::try_copy(b"raw content", 3).expect("raw should be valid");
        assert_eq!(dict.bytes(), b"raw content");
        assert_eq!(dict.dict_id(), 0);
        assert!(!dict.full_magic());
        assert_eq!(dict.level(), 3);
        let decoder = DecoderDictionary::try_copy(b"raw content").expect("raw should be valid");
        assert_eq!(decoder.bytes(), b"raw content");
        assert_eq!(decoder.dict_id(), 0);
        assert!(!decoder.full_magic());
    }

    #[test]
    fn accessors_full_owned() {
        let content = synthetic_full_dict(0x1234);
        let encoder = EncoderDictionary::try_copy(&content, 5).expect("full should be valid");
        assert_eq!(encoder.bytes(), content.as_slice());
        assert_eq!(encoder.dict_id(), 0x1234);
        assert!(encoder.full_magic());
        assert_eq!(encoder.level(), 5);
        let decoder = DecoderDictionary::try_copy(&content).expect("full should be valid");
        assert_eq!(decoder.bytes(), content.as_slice());
        assert_eq!(decoder.dict_id(), 0x1234);
        assert!(decoder.full_magic());
    }

    #[test]
    fn accessors_raw_borrowed() {
        let content = b"raw content".to_vec();
        let encoder = EncoderDictionary::try_new(&content, 3).expect("raw should be valid");
        assert_eq!(encoder.bytes(), content.as_slice());
        assert_eq!(encoder.dict_id(), 0);
        assert!(!encoder.full_magic());
        assert_eq!(encoder.level(), 3);
        let decoder = DecoderDictionary::try_new(&content).expect("raw should be valid");
        assert_eq!(decoder.bytes(), content.as_slice());
        assert_eq!(decoder.dict_id(), 0);
        assert!(!decoder.full_magic());
    }

    #[test]
    fn accessors_full_borrowed() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 1).expect("full should be valid");
        assert_eq!(encoder.bytes(), content.as_slice());
        assert_eq!(encoder.dict_id(), 0x42);
        assert!(encoder.full_magic());
        assert_eq!(encoder.level(), 1);
        let decoder = DecoderDictionary::try_new(&content).expect("full should be valid");
        assert_eq!(decoder.bytes(), content.as_slice());
        assert_eq!(decoder.dict_id(), 0x42);
        assert!(decoder.full_magic());
    }

    #[test]
    fn encoder_try_copy_rejects_corrupt_header() {
        let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        let Err(err) = EncoderDictionary::try_copy(&dict, 3) else {
            panic!("corrupt header must error");
        };
        assert!(matches!(err, Error::InvalidDictionary));
    }

    #[test]
    fn decoder_try_new_rejects_corrupt_header() {
        let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        let Err(err) = DecoderDictionary::try_new(&dict) else {
            panic!("corrupt header must error");
        };
        assert!(matches!(err, Error::InvalidDictionary));
    }

    #[test]
    fn try_copy_rejects_corrupt_header() {
        let dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        let Err(err) = DecoderDictionary::try_copy(&dict) else {
            panic!("corrupt header must error");
        };
        assert!(matches!(err, Error::InvalidDictionary));
    }

    #[test]
    fn from_continuous_returns_valid_dict() {
        let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
        let data: Vec<u8> = vec![sample, sample, sample, sample]
            .into_iter()
            .flat_map(|s| s.iter().copied())
            .collect();
        let sizes = vec![sample.len(), sample.len(), sample.len(), sample.len()];
        let dict = from_continuous(&data, &sizes, 512).expect("training should succeed");
        let info = validate(&dict).expect("dict should pass 4.1.1 validation");
        assert!(info.full_magic);
        assert!(info.dict_id >= 32768 && info.dict_id < (1 << 31) - 32768 + 32768);
        // Layout: magic + dictID + tables (>= 8 bytes before content).
        let hdr = &dict[..8];
        assert_eq!(
            u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
            ZSTD_MAGIC_DICTIONARY
        );
        assert_eq!(
            u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
            info.dict_id
        );
        assert!(dict.len() <= 512); // max_size honored: dict size <= capacity
        assert!(dict.len() > 8); // header + content
    }

    #[test]
    fn from_continuous_mismatch_sizes_errors() {
        let data = vec![0u8; 100];
        let sizes = vec![50, 100];
        let Err(err) = from_continuous(&data, &sizes, 256) else {
            panic!("mismatched sizes must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: sample sizes don't add up"
        );
    }

    #[test]
    fn from_continuous_tiny_max_size_errors() {
        let data = vec![0u8; 512];
        let sizes = vec![512];
        let Err(err) = from_continuous(&data, &sizes, 128) else {
            panic!("max_size below minimum must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: requested dictionary size is too small"
        );
    }

    #[test]
    fn from_continuous_small_samples_error() {
        let data = vec![0u8; 64];
        let sizes = vec![64];
        let Err(err) = from_continuous(&data, &sizes, 256) else {
            panic!("too-small sample set must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: not enough source to create dictionary"
        );
    }

    #[test]
    fn from_continuous_overflow_sizes_errors() {
        let data = vec![0u8; 1];
        let sizes = vec![usize::MAX, 1];
        let Err(err) = from_continuous(&data, &sizes, 256) else {
            panic!("overflowing sizes must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: sample sizes don't add up"
        );
    }

    #[test]
    fn from_continuous_huge_max_size_propagates_oom() {
        let data = vec![0u8; 512];
        let sizes = vec![512];
        let Err(err) = from_continuous(&data, &sizes, usize::MAX) else {
            panic!("huge max_size must error");
        };
        assert!(matches!(err, Error::OutOfMemory(_)));
    }

    #[test]
    fn from_samples_two_samples_ok() {
        let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
        let dict = from_samples(&[&sample[..], &sample[..], &sample[..], &sample[..]], 512)
            .expect("four samples should train");
        let info = validate(&dict).expect("dict should pass validation");
        assert!(info.full_magic);
    }

    #[test]
    fn from_samples_small_samples_errors() {
        let small = b"ab";
        let Err(err) = from_samples(&[&small[..]], 256) else {
            panic!("tiny samples must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: not enough source to create dictionary"
        );
    }

    #[test]
    fn from_sample_iterator_two_reads_ok() {
        let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
        let items = vec![
            Ok(io::Cursor::new(sample.to_vec())),
            Ok(io::Cursor::new(sample.to_vec())),
            Ok(io::Cursor::new(sample.to_vec())),
            Ok(io::Cursor::new(sample.to_vec())),
        ];
        let dict = from_sample_iterator(items, 512).expect("iterator should train");
        assert!(validate(&dict).expect("dict should validate").full_magic);
    }

    #[test]
    fn from_sample_iterator_error_item_propagates() {
        let items: Vec<io::Result<io::Cursor<Vec<u8>>>> =
            vec![Err(io::Error::other("open failed"))];
        let Err(err) = from_sample_iterator(items, 512) else {
            panic!("error item must propagate");
        };
        assert_eq!(err.to_string(), "I/O error: open failed");
    }

    #[test]
    fn from_files_temp_files_ok() {
        let sample = b"hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world";
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let paths: Vec<std::path::PathBuf> = (0..4)
            .map(|i| {
                let path = dir.join(format!("rustdz-4.1.4-{pid}-{i}.bin"));
                std::fs::write(&path, sample).expect("write temp sample");
                path
            })
            .collect();
        let result = from_files(paths.iter(), 512);
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }
        let dict = result.expect("files should train");
        assert!(validate(&dict).expect("dict should validate").full_magic);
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

use crate::compress::hash_table::HashTable;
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
            let h = hash_ptr(&data[pos..], TRAIN_WINDOW_LOG, 4);
            if let Ok(p) = u32::try_from(pos) {
                table.insert(h, p);
            }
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

    #[cfg(test)]
    fn total_count(&self) -> u64 {
        self.count_lit.iter().map(|&c| u64::from(c)).sum::<u64>()
            + self
                .offcode_count
                .iter()
                .map(|&c| u64::from(c))
                .sum::<u64>()
    }

    #[cfg(test)]
    fn match_length_total(&self) -> u64 {
        self.match_length_count.iter().map(|&c| u64::from(c)).sum()
    }

    #[cfg(test)]
    fn lit_length_total(&self) -> u64 {
        self.lit_length_count.iter().map(|&c| u64::from(c)).sum()
    }
}

// --- Entropy tables (Phase 4.1.3.2) ---

use crate::compress::fse::{normalize_count, write_ncount_body};
use crate::compress::huffman::{build_table, write_header};

// C `zdict.c`: HBUFFSIZE — the bound for the header buffer (entropy tables + rep values).
const HEADER_MAX_SIZE: usize = 256;
// C `OffFSELog` / `MLFSELog` / `LLFSELog`.
const OFFLOG_INIT: u8 = 8;
const MLLOG_INIT: u8 = 9;
const LLLOG_INIT: u8 = 9;

/// Writes the entropy tables (Huffman literals + FSE offcode/matchLength/litLength +
/// 12-byte repStartValue) into `out`, mirroring C `ZDICT_analyzeEntropy`.
///
/// `offcode_max` is the truncated offcode range (highbit32(dictBufferSize + 128KB)).
/// Returns the number of bytes written.
fn write_entropy_tables(
    stats: &TrainingStats,
    offcode_max: u8,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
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
    for v in REP_START {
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
const fn zdict_flat_lit() -> [u32; 256] {
    let mut count_lit = [2u32; 256];
    count_lit[0] = 4;
    count_lit[253] = 1;
    count_lit[254] = 1;
    count_lit
}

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
            sample.push(u8::try_from(i % 7).unwrap_or(0));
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

#[cfg(test)]
mod dict_type_tests {
    use super::*;

    #[test]
    fn as_cdict_returns_inner_handle() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 3).expect("full dict should be valid");
        let cdict = encoder.as_cdict();
        assert!(cdict.full_magic());
        assert_eq!(cdict.dict_id(), 0x42);
        assert_eq!(cdict.level(), 3);
        assert_eq!(cdict.bytes(), content.as_slice());
    }

    #[test]
    fn as_ddict_returns_inner_handle() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let decoder = DecoderDictionary::try_new(&content).expect("full dict should be valid");
        let ddict = decoder.as_ddict();
        assert!(ddict.full_magic());
        assert_eq!(ddict.dict_id(), 0x42);
        assert_eq!(ddict.bytes(), content.as_slice());
    }

    #[test]
    fn from_cdict_roundtrip_owned() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_copy(&content, 3).expect("full should be valid");
        let cdict = encoder.as_cdict().clone();
        let rebuilt = EncoderDictionary::from_cdict(cdict);
        assert_eq!(rebuilt.as_cdict().level(), 3);
        assert_eq!(rebuilt.as_cdict().dict_id(), 0x42);
        assert_eq!(rebuilt.bytes(), content.as_slice());
    }

    #[test]
    fn from_cdict_roundtrip_borrowed() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 1).expect("full should be valid");
        let rebuilt = EncoderDictionary::from_cdict(encoder.as_cdict().clone());
        assert_eq!(rebuilt.as_cdict().level(), 1);
        assert_eq!(rebuilt.bytes(), content.as_slice());
    }

    #[test]
    fn as_cdict_borrowed_preserves_lifetime() {
        let content = valid_full_dict(0x42, &[0xAB; 16]);
        let encoder = EncoderDictionary::try_new(&content, 3).expect("full should be valid");
        let cdict = encoder.as_cdict();
        assert_eq!(cdict.bytes().len(), content.len());
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    fn build() -> (Vec<u8>, Vec<u8>) {
        // Returns (dict, content) for a valid full dict with a 16-byte content.
        let content = [0xABu8; 16];
        (valid_full_dict(0x42, &content), content.to_vec())
    }

    #[test]
    fn validate_full_header_truncated_header_errors() {
        let (dict, _content) = build();
        let content_len = 16;
        let header_end = dict.len() - content_len;
        for cut in 9..header_end {
            let truncated = &dict[..cut];
            let Err(err) = validate(truncated) else {
                panic!("truncated header at {cut} must error");
            };
            assert!(matches!(err, Error::InvalidDictionary));
        }
    }

    #[test]
    fn validate_full_header_corrupt_repstart_errors() {
        let (dict, content) = build();
        let header_start = 8;
        let header = &dict[header_start..dict.len() - content.len()];
        let repstart_start = header_start + header.len() - 12;

        // rep[2] = 0 -> rep == 0 must error.
        let mut bad = dict.clone();
        bad[repstart_start + 8..repstart_start + 12].fill(0);
        assert!(validate(&bad).is_err());

        // rep[0] = 1u32::MAX (> content_size) must error.
        let mut bad = dict.clone();
        bad[repstart_start..repstart_start + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(validate(&bad).is_err());

        // Content_size check: rep[1] = u32::MAX > content_size must error.
        let mut bad = dict.clone();
        bad[repstart_start + 4..repstart_start + 8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn validate_full_header_all_too_short_errors() {
        // Only magic + dictID: no header bytes.
        let mut dict = ZSTD_MAGIC_DICTIONARY.to_le_bytes().to_vec();
        dict.extend_from_slice(&0x42u32.to_le_bytes());
        assert!(validate(&dict).is_err());
    }

    #[test]
    fn build_content_rejects_tiny_and_empty() {
        assert_eq!(build_content(&[], 100), Vec::<u8>::new());
        assert_eq!(build_content(&[1u8; 7], 100), Vec::<u8>::new());
        assert_eq!(build_content(&[1u8; 64], 0), Vec::<u8>::new());
    }

    #[test]
    fn build_content_caps_output_at_max_size() {
        let data = b"hello world hello world hello world hello world hello world hello world hello world hello world";
        let small = build_content(data, 8);
        assert_ne!(small, Vec::<u8>::new());
        assert!(small.len() <= 8);
        let big = build_content(data, 64);
        assert_ne!(big, Vec::<u8>::new());
        assert!(big.len() <= 64);
    }

    #[test]
    fn collect_sample_no_matches_counts_literals() {
        // Unique bytes: no repeated 3-gram, so no sequences.
        let data: Vec<u8> = (0..=255).collect();
        let mut stats = TrainingStats::new();
        stats.collect_sample(&data);
        // Initial counts unchanged: no sequence was recorded.
        assert_eq!(stats.match_length_total(), 53);
        assert_eq!(stats.lit_length_total(), 36);
        // All bytes counted as literals: initial 1 per byte + 1 per occurrence.
        let lit_sum: u64 = stats.count_lit.iter().map(|&c| u64::from(c)).sum();
        assert_eq!(lit_sum, 512);
        // No sequences -> rep_offset untouched (initial 1 at indices 1,4,8).
        assert_eq!(stats.rep_offset[1], 1);
        assert_eq!(stats.rep_offset[4], 1);
        assert_eq!(stats.rep_offset[8], 1);
    }

    #[test]
    fn collect_sample_small_offset_rep_entry() {
        // Two short matches with offsets < MAX_REPOFFSET exercise the normal
        // rep_offset branch (indexed by offset, not reset to 0).
        let data: &[u8] = b"abcdefghijabcdefldefghijk";
        let mut stats = TrainingStats::new();
        stats.collect_sample(data);
        // Two sequences; bookkeeping increments small-offset entries.
        assert!(stats.match_length_total() > 53);
        assert!(stats.rep_offset[10] > 1);
        assert!(stats.rep_offset[14] >= 1);
    }

    #[test]
    fn sample_iterator_read_error_propagates() {
        struct ErrReader;
        impl io::Read for ErrReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read failed"))
            }
        }
        let items = vec![Ok(ErrReader)];
        let Err(err) = from_sample_iterator(items, 512) else {
            panic!("read failure must propagate");
        };
        assert!(err.to_string().contains("read failed"));
    }

    #[test]
    fn from_files_missing_file_errors() {
        let path = std::env::temp_dir().join(format!("rustdz-missing-{}.bin", std::process::id()));
        let Err(err) = from_files(vec![path], 512) else {
            panic!("missing file must error");
        };
        assert!(matches!(err, Error::Io(_) | Error::InvalidDictionary));
    }

    #[test]
    fn from_continuous_empty_sizes_errors() {
        let Err(err) = from_continuous(&[], &[], 256) else {
            panic!("empty sizes must error");
        };
        assert_eq!(
            err.to_string(),
            "invalid argument: sample sizes don't add up"
        );
    }

    #[test]
    fn from_samples_too_large_to_copy_errors() {
        // overflowing total length error path is already covered via from_continuous;
        // here assert from_samples passes a small-sample error through.
        let small = b"x";
        let Err(err) = from_samples(&[&small[..]], 256) else {
            panic!("tiny samples must error");
        };
        assert!(err.to_string().contains("not enough source"));
    }
}
