//! Train a dictionary from various sources.
//!
//! A dictionary can help improve the compression of small files.
//! The dictionary must be present during decompression,
//! but can be shared across multiple "similar" files.
//!

pub(crate) mod entropy;
pub(crate) mod finalize;
pub(crate) mod prepared;
pub(crate) mod state;
pub(crate) mod stats;
mod train;
pub(crate) mod training;

pub use prepared::{CDict, DDict, DecoderDictionary, EncoderDictionary};
pub(crate) use state::{DictState, validate};
pub(crate) use stats::TrainingStats;
pub use train::{from_continuous, from_files, from_sample_iterator, from_samples};
pub(crate) use training::assemble_dict;

#[cfg(test)]
pub(crate) use entropy::{HEADER_MAX_SIZE, write_entropy_tables};
#[cfg(test)]
pub(crate) use prepared::DictBytes;
#[cfg(test)]
pub(crate) use state::ZSTD_MAGIC_DICTIONARY;
#[cfg(test)]
pub(crate) use training::{build_content, valid_full_dict};

#[cfg(test)]
mod tests;
