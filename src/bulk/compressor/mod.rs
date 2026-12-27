//! Bulk compressor.

pub(crate) mod compress;
pub(crate) mod config;

pub use config::Compressor;

#[cfg(test)]
mod tests;
