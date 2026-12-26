//! Train a dictionary from various sources.
//!
//! A dictionary can help improve the compression of small files.
//! The dictionary must be present during decompression,
//! but can be shared across multiple "similar" files.
//!

use std::borrow::Cow;
use std::io;

use crate::compress::histogram::histogram;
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
        });
    };
    let (chunks, _) = head.as_chunks::<4>();
    let magic = chunks[0];
    let dict_id_bytes = chunks[1];
    if u32::from_le_bytes(magic) == ZSTD_MAGIC_DICTIONARY {
        validate_full_header(rest)?;
        Ok(DictInfo {
            full_magic: true,
            dict_id: u32::from_le_bytes(dict_id_bytes),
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

/// Reference-window prefix from the dictionary: raw bytes verbatim; a prepared
/// full dictionary exposes the bytes after its 8-byte magic+dictID header.
pub(crate) fn dict_prefix<'a>(dict: &'a DictState<'a>) -> &'a [u8] {
    match dict {
        DictState::Raw(b) => b,
        DictState::Prepared(d) if d.full_magic() && d.bytes().len() >= 8 => &d.bytes()[8..],
        DictState::Prepared(d) => d.bytes(),
        DictState::DecoderPrepared(d) if d.full_magic() && d.bytes().len() >= 8 => &d.bytes()[8..],
        DictState::DecoderPrepared(d) => d.bytes(),
    }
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

    let mut stats = TrainingStats::default();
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
const FASTCOVER_F: u8 = 20;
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
        let h = hash_ptr(&data[e..], FASTCOVER_F, MinMatch8) as usize;
        if segment_freqs[h] == 0 {
            score += freqs[h];
        }
        segment_freqs[h] += 1;
        // Drop first position once window exceeds k.
        if e - seg_begin + 1 > FASTCOVER_K - FASTCOVER_D + 1 {
            let del = hash_ptr(&data[seg_begin..], FASTCOVER_F, MinMatch8) as usize;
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
    for window in data.windows(FASTCOVER_D) {
        freqs[hash_ptr(window, FASTCOVER_F, MinMatch8) as usize] += 1;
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
        for window in data[best_begin..]
            .windows(FASTCOVER_D)
            .take(best_end - best_begin)
        {
            let h = hash_ptr(window, FASTCOVER_F, MinMatch8) as usize;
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
    let mut stats = TrainingStats::default();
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

// --- Training statistics (Phase 4.1.3.1) ---

const MAX_LL: usize = 35;
const MAX_ML: usize = 52;
const MAX_OFFCODE: usize = 30;
const MAX_REPOFFSET: usize = 1024;
const REP_NUM: u32 = 3;
const MIN_MATCH: usize = 3;
const TRAIN_WINDOW_LOG: u8 = 21;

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

impl Default for TrainingStats {
    fn default() -> Self {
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
}

impl TrainingStats {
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
                MinMatch4,
            );
            let h = hash_ptr(&data[pos..], TRAIN_WINDOW_LOG, MinMatch4);
            if let Ok(p) = u32::try_from(pos) {
                table.insert(h, p);
            }
            if let Some(m) = match_ {
                let ll = u32::try_from(pos - lit_start).unwrap_or(u32::MAX);
                let off_base = m.offset + REP_NUM;
                sequences.push((ll, off_base, m.length));
                let h = histogram(&data[lit_start..pos]);
                for (c, &ch) in self.count_lit.iter_mut().zip(h.iter()) {
                    *c += ch;
                }
                pos += m.length as usize;
                lit_start = pos;
            } else {
                pos += 1;
            }
        }

        // trailing literal run
        if lit_start < data.len() {
            let h = histogram(&data[lit_start..]);
            for (c, &ch) in self.count_lit.iter_mut().zip(h.iter()) {
                *c += ch;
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
use crate::compress::params::MinMatch::{MinMatch4, MinMatch8};
use crate::workspace::EntropyScratch;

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
    let mut off_norm = vec![0i16; offcode_max + 1];
    normalize_count(
        &mut off_norm,
        &stats.offcode_count,
        offcode_max,
        off_total,
        OFFLOG_INIT,
        true,
    )?;
    let ml_total: u32 = stats.match_length_count.iter().sum();
    let mut ml_norm = vec![0i16; stats.match_length_count.len()];
    normalize_count(
        &mut ml_norm,
        &stats.match_length_count,
        MAX_ML,
        ml_total,
        MLLOG_INIT,
        true,
    )?;
    let ll_total: u32 = stats.lit_length_count.iter().sum();
    let mut ll_norm = vec![0i16; stats.lit_length_count.len()];
    normalize_count(
        &mut ll_norm,
        &stats.lit_length_count,
        MAX_LL,
        ll_total,
        LLLOG_INIT,
        true,
    )?;

    // --- Write (C: HUF_writeCTable_wksp + FSE_writeNCount ×3) ---
    let mut bytes = Vec::new();
    let mut entropy = EntropyScratch::default();
    write_header(&table, HEADER_MAX_SIZE, &mut entropy)?;
    bytes.extend_from_slice(&entropy.huf_header_buf);

    // Entries beyond offcode_max are absent from the normalized table (writeNCount
    // writes the full OFFCODE_MAX range, mirroring C's FSE_writeNCount).
    let mut off_write = vec![0i16; MAX_OFFCODE + 1];
    off_write[..=offcode_max].copy_from_slice(&off_norm);
    let mut off_bytes = Vec::new();
    write_ncount_body(&mut off_bytes, &off_write, MAX_OFFCODE, OFFLOG_INIT)?;
    bytes.extend_from_slice(&off_bytes);

    let mut ml_bytes = Vec::new();
    write_ncount_body(&mut ml_bytes, &ml_norm, MAX_ML, MLLOG_INIT)?;
    bytes.extend_from_slice(&ml_bytes);

    let mut ll_bytes = Vec::new();
    write_ncount_body(&mut ll_bytes, &ll_norm, MAX_LL, LLLOG_INIT)?;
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
mod tests;
