//! Dictionary training entry points: `from_*` and the shared
//! `train_from_iter` pipeline.

use std::io;

use super::state::{invalid_dictionary, validate};
use super::{TrainingStats, assemble_dict};
use crate::error::Error;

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
